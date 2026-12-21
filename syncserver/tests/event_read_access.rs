use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use syncserver::{
    auth::{permissions, Principal, Role},
    config::AppConfig,
    routes::{contacts, events},
    state::AppState,
};
use tower::ServiceExt;

#[tokio::test]
async fn event_reads_require_an_active_user_session_and_read_permission() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = AppConfig::default();
    config.database.path = Some(dir.path().join("events.json").display().to_string());
    let state = AppState::new(config).await;
    let issue = |permissions: Vec<String>| {
        state.session_store.create_session(Principal::User {
            id: "fixture-user".into(),
            role: Role {
                name: "fixture-role".into(),
                precedence: 1,
                permissions,
            },
        })
    };
    let allowed = issue(vec![permissions::EVENTS_READ.into()]);
    let restricted = issue(vec![]);
    let contact_reader = issue(vec![permissions::CONTACTS_READ.into()]);
    let revoked = issue(vec![permissions::EVENTS_READ.into()]);
    state.session_store.revoke(&revoked.token);
    let device = state.session_store.create_session(Principal::Device {
        id: "fixture-device".into(),
    });
    state
        .hot_store
        .append_event(syncserver::domain::SmsEvent {
            id: "fixture-id".into(),
            state: syncserver::domain::EventState::New,
            server_received_at: chrono::Utc::now(),
            sender: "private sender".into(),
            content: "private body".into(),
            parsed_code: Some("private code".into()),
            device_id: "private device".into(),
            content_hash: "private hash".into(),
            iccid: Some("private sim".into()),
            number_e164: Some("private number".into()),
            sim_slot_index: Some(1),
            source: syncserver::domain::EventSource::AndroidSms,
            claimed_by: None,
            claimed_at: None,
            device_received_at: None,
        })
        .await;
    let app = Router::new()
        .route("/api/v1/events", get(events::list_events))
        .route("/api/v1/event-summaries", get(events::list_summaries))
        .route("/api/v1/contacts", get(contacts::list_contacts))
        .with_state(state);

    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&revoked.token), StatusCode::UNAUTHORIZED),
        (Some(&device.token), StatusCode::UNAUTHORIZED),
        (Some(&restricted.token), StatusCode::FORBIDDEN),
        (Some(&allowed.token), StatusCode::OK),
    ] {
        for path in ["/api/v1/events", "/api/v1/event-summaries"] {
            let mut builder = Request::builder().uri(path);
            if let Some(token) = token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            let response = app
                .clone()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            if path.ends_with("summaries") && expected == StatusCode::OK {
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap();
                let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let rows = data["events"].as_array().unwrap();
                assert_eq!(rows.len(), 1);
                let row = rows[0].as_object().unwrap();
                assert_eq!(row.len(), 3);
                assert_eq!(row["id"], "fixture-id");
                assert_eq!(row["state"], "new");
                assert!(row["server_received_at"].is_string());
            }
        }
    }

    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&allowed.token), StatusCode::FORBIDDEN),
        (Some(&contact_reader.token), StatusCode::OK),
    ] {
        let mut builder = Request::builder().uri("/api/v1/contacts");
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}
