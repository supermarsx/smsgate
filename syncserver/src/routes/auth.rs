//! Authentication endpoints for simple_signin, domain_signin, and OAuth callbacks.

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::IntoResponse,
    Json,
};
use lettre::{
    message::Mailbox, transport::smtp::authentication::Credentials, AsyncSmtpTransport,
    AsyncTransport, Message, Tokio1Executor,
};
use serde::Deserialize;
use totp_rs::{Algorithm, Builder, Secret};
use tracing;

use crate::{
    auth::{domain::authenticate_domain, oauth, Principal},
    config::{AuthMode, UiAuthModes},
    error::AppError,
    routes::context::RequestContext,
    state::AppState,
};

/// Request payload for login.
#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    /// Auth mode to use (simple_signin/domain_signin/oauth).
    pub mode: AuthMode,
    /// Username/subject.
    pub username: String,
    /// Password/secret (simple/domain).
    pub password: Option<String>,
    /// Optional TOTP code for admin accounts.
    pub totp_code: Option<String>,
    /// OAuth issuer in callback (stub).
    pub issuer: Option<String>,
    /// OAuth audience/client id (stub).
    pub audience: Option<String>,
    /// Raw ID token for OAuth/OIDC login.
    pub id_token: Option<String>,
}

/// Response payload after successful login.
#[derive(Debug, serde::Serialize)]
pub struct LoginResponse {
    pub session_token: String,
    pub user_id: String,
    pub role: String,
    pub expires_at: String,
}

/// Request body for refresh.
#[derive(Debug, Deserialize)]
pub struct RefreshRequest {
    pub session_token: String,
}

/// GET /api/v1/config/public-auth-modes: no provider URLs or secrets.
pub async fn available_modes(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.config.read().await;
    let modes = &cfg.config.auth.modes;
    Json(serde_json::json!({"authModes": UiAuthModes {
        oauth: modes.contains(&AuthMode::Oauth),
        simple_signin: modes.contains(&AuthMode::SimpleSignin),
        domain_signin: modes.contains(&AuthMode::DomainSignin),
    }}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcCallback {
    code: String,
    state: String,
    browser_proof: String,
}

async fn require_oidc_enabled(state: &AppState) -> Result<(), AppError> {
    if !state
        .config
        .read()
        .await
        .config
        .auth
        .modes
        .contains(&AuthMode::Oauth)
    {
        return Err(AppError::Validation("SSO sign-in is disabled".into()));
    }
    Ok(())
}

pub async fn start_oidc(State(state): State<AppState>) -> Result<impl IntoResponse, AppError> {
    require_oidc_enabled(&state).await?;
    let request = oauth::begin().await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(request)))
}

pub async fn finish_oidc(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(payload): Json<OidcCallback>,
) -> Result<impl IntoResponse, AppError> {
    require_oidc_enabled(&state).await?;
    let (principal, valid_until) =
        oauth::finish(payload.code, &payload.state, &payload.browser_proof).await?;
    require_oidc_enabled(&state).await?;
    let Principal::User { id, .. } = &principal else {
        return Err(AppError::Internal("unexpected SSO principal".into()));
    };
    let session = state
        .session_store
        .create_sso_session(principal.clone(), valid_until);
    state
        .audit
        .log_login(
            id.clone(),
            AuthMode::Oauth,
            "success".into(),
            ctx.ip.unwrap_or_else(|| "unknown".into()),
            ctx.user_agent,
            false,
            ctx.correlation_id,
        )
        .await;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(LoginResponse {
            session_token: session.token,
            user_id: id.clone(),
            role: principal_role(&principal),
            expires_at: session.expires_at.to_rfc3339(),
        }),
    ))
}

/// POST /api/v1/auth/login
pub async fn login(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(payload): Json<LoginRequest>,
) -> Result<impl IntoResponse, AppError> {
    perform_login(state, ctx, payload).await
}

/// POST /api/v1/auth/simple_signin (alias)
pub async fn simple_signin(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(mut payload): Json<LoginRequest>,
) -> Result<impl IntoResponse, AppError> {
    payload.mode = AuthMode::SimpleSignin;
    perform_login(state, ctx, payload).await
}

/// POST /api/v1/auth/domain_signin (alias)
pub async fn domain_signin(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(mut payload): Json<LoginRequest>,
) -> Result<impl IntoResponse, AppError> {
    payload.mode = AuthMode::DomainSignin;
    perform_login(state, ctx, payload).await
}

async fn perform_login(
    state: AppState,
    ctx: RequestContext,
    payload: LoginRequest,
) -> Result<impl IntoResponse, AppError> {
    let cfg = state.config.read().await.config.clone();
    if !cfg.auth.modes.contains(&payload.mode) {
        let err = AppError::Validation("auth mode disabled".into());
        state
            .audit
            .log_login(
                payload.username.clone(),
                payload.mode,
                "mode_disabled".into(),
                ctx.ip.clone().unwrap_or_else(|| "unknown".into()),
                ctx.user_agent.clone(),
                false,
                ctx.correlation_id.clone(),
            )
            .await;
        tracing::warn!(
            target: "auth",
            mode = ?payload.mode,
            identity = %payload.username,
            "auth mode disabled"
        );
        return Err(err);
    }

    let attempt: Result<(Principal, bool), AppError> = async {
        let mut two_fa_passed = false;
        let principal = match payload.mode {
            AuthMode::SimpleSignin => {
                let store = state.user_store.clone();
                let user = match store
                    .authenticate(&payload.username, payload.password.as_deref().unwrap_or(""))
                {
                    Ok(user) => user,
                    Err(err) => {
                        let locked = store.record_failure(&payload.username);
                        if locked {
                            tracing::warn!(
                                target: "auth",
                                user = %payload.username,
                                "account temporarily locked due to failures"
                            );
                        }
                        return Err(err);
                    }
                };
                enforce_totp(&cfg, &user, payload.totp_code.as_deref())?;
                if cfg.auth.require_admin_totp
                    && user.role.name == "admin"
                    && user.totp_secret.is_some()
                {
                    two_fa_passed = true;
                }
                Ok(Principal::from(user))
            }
            AuthMode::DomainSignin => {
                let password = payload
                    .password
                    .as_deref()
                    .ok_or_else(|| AppError::Validation("password required".into()))?;
                authenticate_domain(&payload.username, password).await
            }
            AuthMode::Oauth => Err(AppError::Validation("OIDC sign-in is not available".into())),
        }?;
        Ok((principal, two_fa_passed))
    }
    .await;

    let (principal, two_fa_passed) = match attempt {
        Ok(ok) => ok,
        Err(err) => {
            let result = err.to_string();
            state
                .audit
                .log_login(
                    payload.username.clone(),
                    payload.mode,
                    result.clone(),
                    ctx.ip.clone().unwrap_or_else(|| "unknown".into()),
                    ctx.user_agent.clone(),
                    false,
                    ctx.correlation_id.clone(),
                )
                .await;
            state
                .audit
                .log_action(
                    format!("identity:{}", payload.username),
                    "auth.login".into(),
                    None,
                    result.clone(),
                    serde_json::json!({ "mode": format!("{:?}", payload.mode) }),
                    ctx.correlation_id.clone(),
                    ctx.ip.clone(),
                    ctx.user_agent.clone(),
                )
                .await;
            tracing::warn!(
                target: "auth",
                mode = ?payload.mode,
                identity = %payload.username,
                error = %result,
                "login failed"
            );
            return Err(err);
        }
    };
    let session = state.session_store.create_session(principal.clone());
    let actor = principal_actor(&principal);
    tracing::info!(
        target: "auth",
        actor = %actor,
        "login succeeded"
    );
    state
        .audit
        .log_login(
            payload.username.clone(),
            payload.mode,
            "success".into(),
            ctx.ip.clone().unwrap_or_else(|| "unknown".into()),
            ctx.user_agent.clone(),
            two_fa_passed,
            ctx.correlation_id.clone(),
        )
        .await;
    state
        .audit
        .log_action(
            actor,
            "auth.login".into(),
            None,
            "success".into(),
            serde_json::json!({ "mode": format!("{:?}", payload.mode) }),
            ctx.correlation_id.clone(),
            ctx.ip.clone(),
            ctx.user_agent.clone(),
        )
        .await;

    Ok((
        StatusCode::OK,
        Json(LoginResponse {
            session_token: session.token.clone(),
            user_id: match &principal {
                Principal::User { id, .. } => id.clone(),
                Principal::Device { id } => id.clone(),
            },
            role: principal_role(&principal),
            expires_at: session.expires_at.to_rfc3339(),
        }),
    ))
}

/// POST /api/v1/auth/logout
pub async fn logout(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(payload): Json<LogoutRequest>,
) -> Result<impl IntoResponse, AppError> {
    let actor = state
        .session_store
        .validate(&payload.session_token)
        .map(|session| principal_actor(&session.principal))
        .unwrap_or_else(|| "session:unknown".into());
    state.session_store.revoke(&payload.session_token);
    state
        .audit
        .log_action(
            actor.clone(),
            "auth.logout".into(),
            None,
            "success".into(),
            serde_json::json!({}),
            ctx.correlation_id.clone(),
            ctx.ip.clone(),
            ctx.user_agent.clone(),
        )
        .await;
    tracing::info!(target: "auth", actor = %actor, "logout completed");
    Ok((StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))))
}

/// Request payload for logout.
#[derive(Debug, Deserialize)]
pub struct LogoutRequest {
    pub session_token: String,
}

/// POST /api/v1/auth/refresh
pub async fn refresh_session(
    State(state): State<AppState>,
    Json(payload): Json<RefreshRequest>,
) -> Result<impl IntoResponse, AppError> {
    let existing = state
        .session_store
        .validate(&payload.session_token)
        .ok_or_else(|| AppError::Validation("invalid session".into()))?;
    if !existing.refreshable {
        return Err(AppError::Validation(
            "SSO session requires a fresh sign-in".into(),
        ));
    }
    // Reissue a new session for the same principal and revoke the old one.
    state.session_store.revoke(&payload.session_token);
    let session = state
        .session_store
        .create_session(existing.principal.clone());
    Ok((
        StatusCode::OK,
        Json(LoginResponse {
            session_token: session.token.clone(),
            user_id: match &existing.principal {
                Principal::User { id, .. } => id.clone(),
                Principal::Device { id } => id.clone(),
            },
            role: principal_role(&existing.principal),
            expires_at: session.expires_at.to_rfc3339(),
        }),
    ))
}

/// Request body for password reset.
#[derive(Debug, Deserialize)]
pub struct PasswordResetRequest {
    pub username: String,
}

/// Request body for password reset confirmation.
#[derive(Debug, Deserialize)]
pub struct PasswordResetConfirmRequest {
    pub token: String,
    pub new_password: String,
}

/// POST /api/v1/auth/password_reset/request
pub async fn request_password_reset(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(payload): Json<PasswordResetRequest>,
) -> Result<impl IntoResponse, AppError> {
    let smtp_cfg = {
        let guard = state.config.read().await;
        guard.config.auth.smtp.clone()
    };
    let Some(smtp_cfg) = smtp_cfg else {
        return Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "error": "password_reset_unavailable",
                "message": "Password reset email is not configured. Contact your administrator."
            })),
        ));
    };

    let token = state
        .user_store
        .issue_reset_token(&payload.username)
        .map_err(|err| AppError::Validation(err.to_string()))?;
    state
        .audit
        .log_action(
            format!("identity:{}", payload.username),
            "auth.password_reset_request".into(),
            None,
            "issued".into(),
            serde_json::json!({ "username": payload.username }),
            ctx.correlation_id.clone(),
            ctx.ip.clone(),
            ctx.user_agent.clone(),
        )
        .await;

    if send_reset_email(&smtp_cfg, &payload.username, &token)
        .await
        .is_err()
    {
        tracing::warn!(target: "auth", "failed to dispatch password reset email");
        return Err(AppError::Internal(
            "password reset email could not be dispatched".into(),
        ));
    }

    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "status": "email_dispatched" })),
    ))
}

/// POST /api/v1/auth/password_reset/confirm
pub async fn confirm_password_reset(
    State(state): State<AppState>,
    ctx: RequestContext,
    Json(payload): Json<PasswordResetConfirmRequest>,
) -> Result<impl IntoResponse, AppError> {
    let user_id = state
        .user_store
        .reset_password(&payload.token, &payload.new_password)?;
    state.session_store.revoke_by_principal(&user_id);
    state
        .audit
        .log_action(
            "password_reset".into(),
            "auth.password_reset_confirm".into(),
            None,
            "success".into(),
            serde_json::json!({}),
            ctx.correlation_id.clone(),
            ctx.ip.clone(),
            ctx.user_agent.clone(),
        )
        .await;
    Ok((StatusCode::OK, Json(serde_json::json!({ "status": "ok" }))))
}

fn enforce_totp(
    cfg: &crate::config::AppConfig,
    user: &crate::auth::users::UserRecord,
    provided_code: Option<&str>,
) -> Result<(), AppError> {
    if cfg.auth.require_admin_totp && user.role.name == "admin" {
        if let Some(secret) = user.totp_secret.as_ref() {
            let secret = Secret::try_from_base32(secret)
                .map_err(|_| AppError::Validation("invalid totp secret".into()))?;
            let totp = Builder::new()
                .with_algorithm(Algorithm::SHA1)
                .with_digits(6)
                .with_skew(1)
                .with_step_duration(30)
                .with_secret(secret)
                .with_issuer(Some("syncserver"))
                .with_account_name(user.username.clone())
                .build()
                .map_err(|_| AppError::Validation("invalid totp".into()))?;
            let code =
                provided_code.ok_or_else(|| AppError::Validation("totp code required".into()))?;
            let matched = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|now| totp.check(code, now.as_secs()));
            if matched.is_none() {
                return Err(AppError::Validation("invalid totp code".into()));
            }
        } else {
            tracing::warn!("admin login without totp secret configured");
        }
    }
    Ok(())
}

fn principal_role(principal: &Principal) -> String {
    match principal {
        Principal::User { role, .. } => role.name.clone(),
        Principal::Device { .. } => "device".into(),
    }
}

/// Render an actor label for audit logging.
fn principal_actor(principal: &Principal) -> String {
    match principal {
        Principal::User { id, .. } => format!("user:{id}"),
        Principal::Device { id } => format!("device:{id}"),
    }
}

/// Dispatch a password reset email when SMTP is configured.
async fn send_reset_email(
    cfg: &crate::config::SmtpConfig,
    username: &str,
    token: &str,
) -> Result<(), AppError> {
    let to: Mailbox = username.parse().map_err(|_| {
        AppError::Validation("username must be a valid email for SMTP reset".into())
    })?;
    let from: Mailbox = cfg
        .from
        .parse()
        .map_err(|err| AppError::Validation(format!("invalid smtp from address: {err}")))?;
    let message = Message::builder()
        .from(from)
        .to(to)
        .subject("syncserver password reset")
        .body(format!(
            "Use this token to reset your syncserver password: {}\nThis token expires in 15 minutes.",
            token
        ))
        .map_err(|err| AppError::Internal(format!("failed to build reset email: {err}")))?;
    let transport_builder = if cfg.use_tls {
        AsyncSmtpTransport::<Tokio1Executor>::relay(&cfg.server)
            .map_err(|err| AppError::Internal(format!("smtp relay config error: {err}")))?
            .port(cfg.port)
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&cfg.server).port(cfg.port)
    };
    let transport_builder = if let Some(user) = &cfg.username {
        transport_builder.credentials(Credentials::new(
            user.clone(),
            cfg.password.clone().unwrap_or_default(),
        ))
    } else {
        transport_builder
    };
    let transport = transport_builder.build();
    transport
        .send(message)
        .await
        .map_err(|err| AppError::Internal(format!("failed to send reset email: {err}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Role, config::AppConfig};

    #[tokio::test]
    async fn logout_revokes_session_and_records_outcome_without_credential() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.database.path = Some(dir.path().join("logout.json").display().to_string());
        config.database.enable_audit_log = true;
        let state = AppState::new(config).await;
        let session = state.session_store.create_session(Principal::User {
            id: "fixture-user".into(),
            role: Role {
                name: "fixture".into(),
                precedence: 1,
                permissions: vec![],
            },
        });

        let response = logout(
            State(state.clone()),
            RequestContext {
                correlation_id: Some("fixture-request".into()),
                ip: None,
                user_agent: None,
            },
            Json(LogoutRequest {
                session_token: session.token.clone(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(state.session_store.validate(&session.token).is_none());
        let entry = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Some(entry) = state
                    .audit
                    .list_audit()
                    .await
                    .into_iter()
                    .find(|entry| entry.action == "auth.logout")
                {
                    break entry;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("logout outcome missing from disposable audit store");
        assert!(
            !serde_json::to_string(&entry)
                .unwrap()
                .contains(session.token.as_str()),
            "logout audit entry must not contain the session credential"
        );
        assert_eq!(entry.actor, "user:fixture-user");
        assert_eq!(entry.result, "success");
        assert_eq!(entry.correlation_id.as_deref(), Some("fixture-request"));
        assert_eq!(entry.details, serde_json::json!({}));
    }

    #[tokio::test]
    async fn password_reset_without_mail_is_unavailable_without_issuance() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::default();
        config.database.path = Some(dir.path().join("reset.json").display().to_string());
        config.database.enable_audit_log = true;
        config.auth.smtp = None;
        let state = AppState::new(config).await;
        let response = request_password_reset(
            State(state.clone()),
            RequestContext {
                correlation_id: None,
                ip: None,
                user_agent: None,
            },
            Json(PasswordResetRequest {
                username: "fixture-user@example.invalid".into(),
            }),
        )
        .await
        .unwrap()
        .into_response();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let response_json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            response_json
                .get("error")
                .and_then(serde_json::Value::as_str),
            Some("password_reset_unavailable")
        );
        assert!(response_json.get("reset_token").is_none());
        assert!(state
            .audit
            .list_audit()
            .await
            .iter()
            .all(|entry| entry.action != "auth.password_reset_request"));
    }
}
