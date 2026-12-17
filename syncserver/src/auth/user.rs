//! User authentication backed only by server-issued bearer sessions.

use std::sync::Arc;

use axum::{
    async_trait,
    extract::{FromRef, FromRequestParts},
    http::{request::Parts, HeaderMap, StatusCode},
};

use crate::auth::{session::SessionStore, AuthContext, Principal};

/// An authenticated human principal. Request headers cannot assert a role or identity.
pub struct UserAuth(pub AuthContext);

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()).then_some(token)
}

pub(crate) fn authenticate_user(sessions: &SessionStore, token: &str) -> Option<AuthContext> {
    let session = sessions.validate(token)?;
    if !matches!(&session.principal, Principal::User { .. }) {
        return None;
    }
    Some(AuthContext {
        principal: session.principal,
    })
}

#[async_trait]
impl<S> FromRequestParts<S> for UserAuth
where
    Arc<SessionStore>: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let sessions = Arc::<SessionStore>::from_ref(state);
        bearer_token(&parts.headers)
            .and_then(|token| authenticate_user(&sessions, token))
            .map(Self)
            .ok_or((StatusCode::UNAUTHORIZED, "missing or invalid session"))
    }
}
