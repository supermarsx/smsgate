use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::get,
    Router,
};
use syncserver::{
    auth::{permissions, Principal, Role},
    config::AppConfig,
    routes::events,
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
    let revoked = issue(vec![permissions::EVENTS_READ.into()]);
    state.session_store.revoke(&revoked.token);
    let device = state.session_store.create_session(Principal::Device {
        id: "fixture-device".into(),
    });
    let app = Router::new()
        .route("/api/v1/events", get(events::list_events))
        .with_state(state);

    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&revoked.token), StatusCode::UNAUTHORIZED),
        (Some(&device.token), StatusCode::UNAUTHORIZED),
        (Some(&restricted.token), StatusCode::FORBIDDEN),
        (Some(&allowed.token), StatusCode::OK),
    ] {
        let mut builder = Request::builder().uri("/api/v1/events");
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
