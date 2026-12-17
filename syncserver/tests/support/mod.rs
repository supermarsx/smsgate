use syncserver::{auth::Principal, state::AppState};

pub async fn admin_bearer(state: &AppState, id: &str) -> String {
    let role = state.rbac.read().await.role_by_name("admin").unwrap();
    let session = state.session_store.create_session(Principal::User {
        id: id.into(),
        role,
    });
    format!("Bearer {}", session.token)
}
