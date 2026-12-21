//! Event state transition endpoints (claim/verify/reject).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};

use crate::{
    auth::{permissions, user::UserAuth},
    domain::EventState,
    error::AppError,
    routes::context::RequestContext,
    state::AppState,
    ws_types::ServerMessage,
};

/// Body for state update endpoint to match UI contract.
#[derive(Debug, serde::Deserialize)]
pub struct StateUpdateRequest {
    pub state: EventState,
}

/// Query params for event listing.
#[derive(Debug, serde::Deserialize)]
pub struct ListEventsQuery {
    /// Fetch events older than this id.
    pub before: Option<String>,
    /// Maximum number of events to return.
    pub limit: Option<usize>,
}

/// Minimal operator view. An explicit allowlist keeps future SmsEvent fields off the wire.
#[derive(serde::Serialize)]
struct EventSummary {
    id: String,
    state: EventState,
    server_received_at: chrono::DateTime<chrono::Utc>,
}

/// GET /api/v1/event-summaries; requires exactly the same access as the event feed.
pub async fn list_summaries(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Query(query): Query<ListEventsQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    require_events_read(&user)?;
    let cap = state.config.read().await.config.server.ws_snapshot_limit as usize;
    let limit = query.limit.unwrap_or(cap).min(cap);
    let events = if let Some(anchor) = query.before {
        state.hot_store.page_before(&anchor, limit).await
    } else {
        state.hot_store.latest(limit).await
    };
    let events: Vec<_> = events
        .into_iter()
        .map(|event| EventSummary {
            id: event.id,
            state: event.state,
            server_received_at: event.server_received_at,
        })
        .collect();
    Ok(Json(serde_json::json!({ "events": events })))
}

/// GET /api/v1/events
pub async fn list_events(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Query(query): Query<ListEventsQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    require_events_read(&user)?;
    let cfg = state.config.read().await;
    let default_limit = cfg.config.server.ws_snapshot_limit as usize;
    let limit = query
        .limit
        .unwrap_or(default_limit)
        .min(default_limit.max(1));
    drop(cfg);
    let events = if let Some(anchor) = query.before {
        state.hot_store.page_before(&anchor, limit).await
    } else {
        state.hot_store.latest(limit).await
    };
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "events": events })),
    ))
}

/// POST /api/v1/events/:event_id/state (compat with smsgate2)
pub async fn update_event_state(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    ctx: RequestContext,
    Json(body): Json<StateUpdateRequest>,
) -> Result<axum::response::Response, AppError> {
    let target = body.state.clone();
    // Map to specific transition endpoints for permission enforcement.
    let response: axum::response::Response = match target {
        EventState::Claimed => claim_event(UserAuth(user), State(state), Path(event_id), ctx)
            .await?
            .into_response(),
        EventState::Verified => verify_event(UserAuth(user), State(state), Path(event_id), ctx)
            .await?
            .into_response(),
        EventState::Rejected => reject_event(UserAuth(user), State(state), Path(event_id), ctx)
            .await?
            .into_response(),
        EventState::New => return Err(AppError::Validation("cannot transition to new".into())),
    };
    Ok(response)
}

/// DELETE /api/v1/events/:event_id/state (undo to new)
pub async fn reset_event_state(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    ctx: RequestContext,
) -> Result<impl IntoResponse, AppError> {
    // Allow the same permission as claim to undo.
    require_permission(&user, permissions::EVENTS_CLAIM)?;
    let existing = state
        .hot_store
        .get_event(&event_id)
        .await
        .ok_or_else(|| AppError::Validation("event not found".into()))?;
    if existing.state == EventState::New {
        return Ok((StatusCode::OK, Json(EventResponse::from(existing))));
    }
    let mut updated = existing.clone();
    updated.state = EventState::New;
    updated.claimed_by = None;
    updated.claimed_at = None;

    let updated = state
        .hot_store
        .update_event(updated.clone())
        .await
        .ok_or_else(|| AppError::Validation("event not found".into()))?;

    let _ = state.event_tx.send(ServerMessage::EventUpdate {
        event: updated.clone(),
    });

    state
        .audit
        .log_action(
            user.actor_label(),
            "event.reset".into(),
            Some(event_id.clone()),
            "success".into(),
            serde_json::json!({ "from": existing.state, "to": "new" }),
            ctx.correlation_id,
            ctx.ip,
            ctx.user_agent,
        )
        .await;

    Ok((StatusCode::OK, Json(EventResponse::from(updated))))
}

/// Common response payload for event mutations.
#[derive(Debug, serde::Serialize)]
pub struct EventResponse {
    pub id: String,
    pub state: EventState,
}

/// POST /api/v1/events/:id/claim
pub async fn claim_event(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    ctx: RequestContext,
) -> Result<impl IntoResponse, AppError> {
    require_permission(&user, permissions::EVENTS_CLAIM)?;
    let updated = transition_event(
        &state,
        &user.actor_label(),
        &ctx,
        &event_id,
        EventState::Claimed,
        "event.claim",
    )
    .await?;
    Ok((StatusCode::OK, Json(EventResponse::from(updated))))
}

/// POST /api/v1/events/:id/verify
pub async fn verify_event(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    ctx: RequestContext,
) -> Result<impl IntoResponse, AppError> {
    require_permission(&user, permissions::EVENTS_VERIFY)?;
    let updated = transition_event(
        &state,
        &user.actor_label(),
        &ctx,
        &event_id,
        EventState::Verified,
        "event.verify",
    )
    .await?;
    Ok((StatusCode::OK, Json(EventResponse::from(updated))))
}

/// POST /api/v1/events/:id/reject
pub async fn reject_event(
    UserAuth(user): UserAuth,
    State(state): State<AppState>,
    Path(event_id): Path<String>,
    ctx: RequestContext,
) -> Result<impl IntoResponse, AppError> {
    require_permission(&user, permissions::EVENTS_REJECT)?;
    let updated = transition_event(
        &state,
        &user.actor_label(),
        &ctx,
        &event_id,
        EventState::Rejected,
        "event.reject",
    )
    .await?;
    Ok((StatusCode::OK, Json(EventResponse::from(updated))))
}

async fn transition_event(
    state: &AppState,
    actor: &str,
    ctx: &RequestContext,
    event_id: &str,
    target_state: EventState,
    action: &str,
) -> Result<crate::domain::SmsEvent, AppError> {
    let existing = state
        .hot_store
        .get_event(event_id)
        .await
        .ok_or_else(|| AppError::Validation("event not found".into()))?;
    let previous_state = existing.state.clone();

    let next = apply_transition(existing, target_state, actor)?;
    let updated = state
        .hot_store
        .update_event(next.clone())
        .await
        .ok_or_else(|| AppError::Validation("event not found".into()))?;

    // Broadcast and persist the updated event.
    let _ = state.event_tx.send(ServerMessage::EventUpdate {
        event: updated.clone(),
    });
    let persist_states = {
        let cfg = state.config.read().await;
        cfg.config.ingest.persist_states.clone()
    };
    if should_persist(&persist_states, &updated.state) {
        state.persistence_worker.enqueue(updated.clone()).await;
    }
    tracing::info!(
        target: "ingest",
        actor = %actor,
        event_id = %event_id,
        from = ?previous_state,
        to = ?updated.state,
        "event transitioned"
    );
    state
        .audit
        .log_action(
            actor.to_string(),
            action.into(),
            Some(event_id.to_string()),
            "success".into(),
            serde_json::json!({ "from": previous_state, "to": updated.state }),
            ctx.correlation_id.clone(),
            ctx.ip.clone(),
            ctx.user_agent.clone(),
        )
        .await;

    Ok(updated)
}

fn should_persist(states: &[String], target_state: &EventState) -> bool {
    let key = match target_state {
        EventState::New => "new",
        EventState::Claimed => "claimed",
        EventState::Verified => "verified",
        EventState::Rejected => "rejected",
    };
    states.iter().any(|s| s.eq_ignore_ascii_case(key))
}

fn apply_transition(
    mut event: crate::domain::SmsEvent,
    target_state: EventState,
    actor: &str,
) -> Result<crate::domain::SmsEvent, AppError> {
    // Set claim metadata when transitioning out of New into other states.
    if target_state != EventState::New {
        event.claimed_by = Some(actor.to_string());
        event.claimed_at = Some(chrono::Utc::now());
    }
    if event.state == target_state {
        return Ok(event);
    }

    match (event.state.clone(), target_state.clone()) {
        (EventState::New, EventState::Claimed)
        | (EventState::New, EventState::Verified)
        | (EventState::New, EventState::Rejected)
        | (EventState::Claimed, EventState::Verified)
        | (EventState::Claimed, EventState::Rejected) => {
            event.state = target_state;
            Ok(event)
        }
        _ => Err(AppError::Validation("invalid state transition".into())),
    }
}

impl From<crate::domain::SmsEvent> for EventResponse {
    fn from(value: crate::domain::SmsEvent) -> Self {
        Self {
            id: value.id,
            state: value.state,
        }
    }
}

fn require_permission(user: &crate::auth::AuthContext, perm: &str) -> Result<(), AppError> {
    if user.has_permission(perm) {
        Ok(())
    } else {
        Err(AppError::Validation("forbidden".into()))
    }
}

pub(crate) fn require_events_read(user: &crate::auth::AuthContext) -> Result<(), StatusCode> {
    if user.has_permission(permissions::EVENTS_READ) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}
