//! WebSocket gateway for smsgate2 dashboards.

use std::time::Duration;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use tokio::time::{interval, timeout};

use crate::{
    auth::{
        session::SessionStore,
        user::{authenticate_user, bearer_token},
        AuthContext,
    },
    presence::PresenceEntry,
    routes::events::require_events_read,
    state::AppState,
    ws_types::{ClientMessage, ConfigUpdate, PageDirection, PagePayload, ServerMessage},
};

/// Issue a short-lived upgrade ticket for a dashboard authenticated by its bearer.
pub async fn issue_ticket(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(auth) = authenticate_user(&state.session_store, token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(status) = require_events_read(&auth) {
        return status.into_response();
    }
    let Some(ticket) = state.ws_tickets.issue(token) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    (
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        axum::Json(serde_json::json!({ "ticket": ticket })),
    )
        .into_response()
}

/// Upgrade HTTP requests to WebSocket and spawn session tasks.
pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let session_token = if headers.contains_key(axum::http::header::AUTHORIZATION) {
        bearer_token(&headers).map(str::to_owned)
    } else {
        upgrade_ticket(&uri).and_then(|ticket| state.ws_tickets.consume(ticket))
    };
    let Some(token) = session_token else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(auth) = authenticate_user(&state.session_store, &token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if let Err(status) = require_events_read(&auth) {
        return status.into_response();
    }
    if !state.try_acquire_connection().await {
        return (StatusCode::TOO_MANY_REQUESTS, "max connections reached").into_response();
    }

    let slot = ConnectionSlot(state.clone());
    ws.on_upgrade(move |socket| async move {
        let _slot = slot;
        handle_socket(socket, state, peer, auth, token).await;
    })
}

struct ConnectionSlot(AppState);

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.release_connection();
    }
}

struct ReadLease<'a> {
    sessions: &'a SessionStore,
    token: &'a str,
}

impl ReadLease<'_> {
    fn check(&self) -> Result<(), ()> {
        self.auth().map(|_| ())
    }

    fn auth(&self) -> Result<AuthContext, ()> {
        let auth = authenticate_user(self.sessions, self.token).ok_or(())?;
        require_events_read(&auth).map_err(|_| ())?;
        Ok(auth)
    }

    fn allows_message(&self, msg: &ServerMessage) -> Result<bool, ()> {
        let auth = self.auth()?;
        Ok(!matches!(msg, ServerMessage::ContactUpdate(_))
            || auth.has_permission(crate::auth::permissions::CONTACTS_READ))
    }
}

async fn handle_socket(
    mut socket: WebSocket,
    state: AppState,
    peer: std::net::SocketAddr,
    auth: AuthContext,
    token: String,
) {
    let lease = ReadLease {
        sessions: &state.session_store,
        token: &token,
    };
    if lease.check().is_err() {
        return;
    }
    let mut rx = state.subscribe_events();
    let cfg = state.config.read().await;
    let snapshot_limit = cfg.config.server.ws_snapshot_limit as usize;
    drop(cfg);

    if send_welcome(&mut socket, &lease).await.is_err() {
        return;
    }
    if send_config_snapshot(&mut socket, &state, &lease)
        .await
        .is_err()
    {
        return;
    }
    if send_degraded_notice(&mut socket, &state, &lease)
        .await
        .is_err()
    {
        return;
    }
    if send_snapshot(&mut socket, &state, snapshot_limit, &lease)
        .await
        .is_err()
    {
        return;
    }

    let session_span = tracing::info_span!(
        target: "paging",
        "ws_session",
        otel.name = "ws.session",
        peer = %peer,
        actor = %auth.actor_label(),
        connections = state.connection_count.load(std::sync::atomic::Ordering::Relaxed)
    );
    let _guard = session_span.enter();

    let mut recheck = interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = recheck.tick() => {
                if lease.check().is_err() {
                    break;
                }
            }
            msg = socket.recv() => {
                if let Some(Ok(message)) = msg {
                    if handle_client_message(&mut socket, &state, message, &lease)
                        .await
                        .is_err()
                    {
                        break;
                    }
                } else {
                    break;
                }
            }
            broadcast = rx.recv() => {
                match broadcast {
                    Ok(server_msg) => {
                        let send_span = tracing::info_span!(
                            target: "paging",
                            "ws_broadcast",
                            otel.name = "ws.broadcast",
                            message = message_label(&server_msg)
                        );
                        let _guard = send_span.enter();
                        if send_json(&mut socket, &server_msg, &lease).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
    }
}

async fn send_welcome(socket: &mut WebSocket, lease: &ReadLease<'_>) -> Result<(), ()> {
    send_json(socket, &ServerMessage::Welcome { version: "1" }, lease).await
}

async fn send_snapshot(
    socket: &mut WebSocket,
    state: &AppState,
    limit: usize,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    let events = state.hot_store.latest(limit).await;
    let newest_id = events.first().map(|e| e.id.clone());
    let oldest_id = events.last().map(|e| e.id.clone());
    let cfg = state.config.read().await;
    let presence = presence_snapshot(state);
    let metrics = Some(state.metrics.snapshot());
    let message = ServerMessage::Snapshot {
        events,
        newest_id,
        oldest_id,
        limit: cfg.config.server.ws_snapshot_limit,
        presence,
        metrics,
    };
    send_json(socket, &message, lease).await
}

async fn send_config_snapshot(
    socket: &mut WebSocket,
    state: &AppState,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    let snapshot = config_update(state).await;
    send_json(
        socket,
        &ServerMessage::ConfigSnapshot { config: snapshot },
        lease,
    )
    .await
}

async fn send_degraded_notice(
    socket: &mut WebSocket,
    state: &AppState,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    if !state
        .ready_flags
        .hot_store_ready
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        send_json(
            socket,
            &ServerMessage::Degraded {
                reason: "hot_store degraded, using in-memory fallback".into(),
            },
            lease,
        )
        .await?;
    }
    Ok(())
}

async fn handle_client_message(
    socket: &mut WebSocket,
    state: &AppState,
    message: Message,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    lease.check()?;
    match message {
        Message::Text(text) => match serde_json::from_str::<ClientMessage>(&text) {
            Ok(ClientMessage::Ping) => send_json(socket, &ServerMessage::Pong, lease).await?,
            Ok(ClientMessage::ConfigRefresh) => {
                let snapshot = config_update(state).await;
                send_json(
                    socket,
                    &ServerMessage::ConfigSnapshot { config: snapshot },
                    lease,
                )
                .await?;
            }
            Ok(ClientMessage::Subscribe { .. }) => {
                // No-op for now; subscriptions will be enforced when number scoping is added.
            }
            Ok(ClientMessage::PageBefore { anchor_id, limit }) => {
                send_page(
                    socket,
                    state,
                    PageDirection::Before,
                    anchor_id,
                    limit,
                    lease,
                )
                .await?;
            }
            Ok(ClientMessage::PageAfter { anchor_id, limit }) => {
                send_page(socket, state, PageDirection::After, anchor_id, limit, lease).await?;
            }
            Ok(ClientMessage::Page { before, limit }) => {
                if let Some(anchor) = before {
                    send_page(socket, state, PageDirection::Before, anchor, limit, lease).await?;
                }
            }
            Err(_) => {
                if text.trim().eq_ignore_ascii_case("ping") {
                    send_json(socket, &ServerMessage::Pong, lease).await?;
                }
            }
        },
        Message::Ping(_) => {
            // Respond with Pong to keep connection alive.
            let _ = socket.send(Message::Pong(Default::default())).await;
        }
        Message::Close(_) => return Err(()),
        _ => {}
    }
    Ok(())
}

async fn send_json(
    socket: &mut WebSocket,
    msg: &ServerMessage,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    if !lease.allows_message(msg)? {
        return Ok(());
    }
    match serde_json::to_string(msg) {
        Ok(payload) => {
            match timeout(
                Duration::from_secs(5),
                socket.send(Message::Text(payload.into())),
            )
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(()),
                Err(_) => {
                    tracing::warn!(target: "paging", message = message_label(msg), "ws send timeout");
                    Err(())
                }
            }
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to serialize WS message");
            Err(())
        }
    }
}

async fn send_page(
    socket: &mut WebSocket,
    state: &AppState,
    direction: PageDirection,
    anchor_id: String,
    limit: Option<u32>,
    lease: &ReadLease<'_>,
) -> Result<(), ()> {
    let cfg = state.config.read().await;
    let limit = limit
        .unwrap_or(cfg.config.server.ws_snapshot_limit)
        .min(cfg.config.server.ws_snapshot_limit);
    let events = match direction {
        PageDirection::Before => {
            state
                .hot_store
                .page_before(&anchor_id, limit as usize)
                .await
        }
        PageDirection::After => state.hot_store.page_after(&anchor_id, limit as usize).await,
    };
    let oldest_id = events.last().map(|e| e.id.clone());
    let newest_id = events.first().map(|e| e.id.clone());
    let payload = PagePayload {
        direction,
        anchor_id,
        events,
        oldest_id,
        newest_id,
    };
    send_json(socket, &ServerMessage::Page(payload), lease).await
}

fn message_label(msg: &ServerMessage) -> &'static str {
    match msg {
        ServerMessage::Welcome { .. } => "welcome",
        ServerMessage::Snapshot { .. } => "snapshot",
        ServerMessage::Page(_) => "page",
        ServerMessage::EventNew { .. } => "event_new",
        ServerMessage::EventUpdate { .. } => "event_update",
        ServerMessage::PresenceUpdate(_) => "presence_update",
        ServerMessage::ConfigSnapshot { .. } => "config_snapshot",
        ServerMessage::ConfigUpdate { .. } => "config_update",
        ServerMessage::ContactUpdate { .. } => "contact_update",
        ServerMessage::SimUpdate { .. } => "sim_update",
        ServerMessage::Degraded { .. } => "degraded_notice",
        ServerMessage::Pong => "pong",
    }
}

fn presence_snapshot(state: &AppState) -> Vec<crate::ws_types::PresenceUpdate> {
    let sim_inventory = state.sim_inventory.clone();
    state
        .presence
        .all()
        .into_iter()
        .map(|(device_id, entry, presence_state)| {
            map_presence(&device_id, entry, presence_state, sim_inventory.as_ref())
        })
        .collect()
}

fn map_presence(
    device_id: &str,
    entry: PresenceEntry,
    presence_state: crate::domain::PresenceState,
    sims: &crate::sim_inventory::SimInventoryStore,
) -> crate::ws_types::PresenceUpdate {
    let sims = sims.get(device_id).unwrap_or_default();
    crate::ws_types::PresenceUpdate {
        device_id: device_id.to_string(),
        state: presence_state,
        queue_depth: entry.queue_depth,
        last_heartbeat: entry.last_heartbeat,
        device_rtt_ms: entry.device_rtt_ms,
        sims,
    }
}

async fn config_update(state: &AppState) -> ConfigUpdate {
    let cfg = state.config.read().await;
    let envelope = crate::config::UiConfigEnvelope::from_versioned(&cfg);
    ConfigUpdate::from(envelope)
}

fn upgrade_ticket(uri: &axum::http::Uri) -> Option<&str> {
    let mut tickets = uri.query()?.split('&').filter_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "ticket").then_some(value)
    });
    let ticket = tickets.next()?;
    tickets.next().is_none().then_some(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::{permissions, Principal, Role},
        config::AppConfig,
    };

    #[test]
    fn contact_messages_require_contacts_read() {
        let sessions = SessionStore::new(&AppConfig::default().auth);
        let message = ServerMessage::ContactUpdate(crate::ws_types::ContactUpdate {
            number: "+15550100000".into(),
            contact_name: "Synthetic Contact".into(),
            updated_at: chrono::Utc::now(),
        });
        for granted in [false, true] {
            let mut permissions = vec![permissions::EVENTS_READ.into()];
            if granted {
                permissions.push(permissions::CONTACTS_READ.into());
            }
            let session = sessions.create_session(Principal::User {
                id: format!("fixture-contacts-{granted}"),
                role: Role {
                    name: "fixture".into(),
                    precedence: 1,
                    permissions,
                },
            });
            let lease = ReadLease {
                sessions: &sessions,
                token: &session.token,
            };
            assert_eq!(lease.allows_message(&message), Ok(granted));
        }
    }

    #[tokio::test]
    async fn read_lease_fails_after_revocation_or_expiration() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.database.path = Some(dir.path().join("events.json").display().to_string());
        let state = AppState::new(config.clone()).await;
        let principal = Principal::User {
            id: "fixture-user".into(),
            role: Role {
                name: "fixture-viewer".into(),
                precedence: 1,
                permissions: vec![permissions::EVENTS_READ.into()],
            },
        };
        let session = state.session_store.create_session(principal.clone());
        let lease = ReadLease {
            sessions: &state.session_store,
            token: &session.token,
        };
        assert_eq!(lease.check(), Ok(()));
        state.session_store.revoke(&session.token);
        assert!(lease.check().is_err());

        config.auth.session_ttl_secs = 0;
        let expired_sessions = SessionStore::new(&config.auth);
        let expired = expired_sessions.create_session(principal);
        let lease = ReadLease {
            sessions: &expired_sessions,
            token: &expired.token,
        };
        assert!(lease.check().is_err());
    }
}
