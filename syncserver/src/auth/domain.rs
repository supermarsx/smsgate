//! LDAPS sign-in. Operator-provided settings never come from the HTTP request.

use std::{
    env,
    sync::{Arc, LazyLock},
    time::Duration,
};

use ldap3::{ldap_escape, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions};
use tokio::sync::Semaphore;

use crate::{
    auth::{permissions, Principal, Role},
    error::AppError,
};

const STEP_TIMEOUT: Duration = Duration::from_secs(5);
static BINDS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(16));
// Reqwest and LDAP may enable different providers on the same rustls version.
// Pin this connection's provider; never change process-wide TLS for other clients.
static TLS_CONFIG: LazyLock<Option<Arc<rustls::ClientConfig>>> = LazyLock::new(|| {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return None;
    }
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .ok()?;
    Some(Arc::new(
        builder.with_root_certificates(roots).with_no_client_auth(),
    ))
});

struct Directory {
    url: reqwest::Url,
    bind_dn: String,
    bind_password: String,
    base_dn: String,
    user_attr: &'static str,
    group_dn: String,
}

fn unavailable() -> AppError {
    AppError::Validation("directory sign-in is unavailable".into())
}

fn denied() -> AppError {
    AppError::Validation("invalid directory credentials or account not permitted".into())
}

fn ldaps_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    (url.scheme() == "ldaps"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

impl Directory {
    fn from_env() -> Result<Self, AppError> {
        fn required(name: &str) -> Result<String, AppError> {
            env::var(name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(unavailable)
        }
        let url = ldaps_url(&required("SYNC_LDAP_URL")?).ok_or_else(unavailable)?;
        let user_attr = match env::var("SYNC_LDAP_USER_ATTR")
            .as_deref()
            .unwrap_or("sAMAccountName")
        {
            "sAMAccountName" => "sAMAccountName",
            "uid" => "uid",
            _ => return Err(unavailable()),
        };
        Ok(Self {
            url,
            bind_dn: required("SYNC_LDAP_BIND_DN")?,
            bind_password: required("SYNC_LDAP_BIND_PASSWORD")?,
            base_dn: required("SYNC_LDAP_BASE_DN")?,
            user_attr,
            group_dn: required("SYNC_LDAP_ALLOWED_GROUP_DN")?,
        })
    }
}

/// Validate startup configuration without connecting to a provider.
pub fn validate_configuration() -> Result<(), AppError> {
    Directory::from_env().map(|_| ())
}

fn search_filter(user_attr: &str, username: &str) -> String {
    format!("({user_attr}={})", ldap_escape(username))
}

fn principal(entry: &SearchEntry, group_dn: &str) -> Option<Principal> {
    // Match the exact directory-returned group DN. No nested-group expansion or
    // case folding that could equate distinct identities on an LDAP provider.
    if entry.dn.is_empty()
        || !entry.attrs.iter().any(|(key, values)| {
            key.eq_ignore_ascii_case("memberOf") && values.iter().any(|value| value == group_dn)
        })
    {
        return None;
    }
    Some(Principal::User {
        id: format!("ldap:{}", entry.dn),
        role: Role {
            name: "manager".into(),
            precedence: 50,
            permissions: [
                permissions::EVENTS_READ,
                permissions::EVENTS_CLAIM,
                permissions::EVENTS_VERIFY,
                permissions::DEVICES_READ,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        },
    })
}

pub async fn authenticate_domain(username: &str, password: &str) -> Result<Principal, AppError> {
    // LDAP can treat an empty password as an unauthenticated bind.
    if username.trim().is_empty()
        || username.len() > 256
        || password.is_empty()
        || password.len() > 1024
    {
        return Err(denied());
    }
    let cfg = Directory::from_env()?;
    let _permit = BINDS.try_acquire().map_err(|_| unavailable())?;
    let settings = LdapConnSettings::new()
        .set_conn_timeout(STEP_TIMEOUT)
        .set_config(TLS_CONFIG.as_ref().cloned().ok_or_else(unavailable)?);
    let (conn, mut ldap) = LdapConnAsync::with_settings(settings, cfg.url.as_str())
        .await
        .map_err(|_| unavailable())?;
    // Dropping the last handle closes the client transport. Avoid library diagnostics
    // that may include server-supplied response details.
    tokio::spawn(async move {
        let _ = conn.drive().await;
    });

    ldap.with_timeout(STEP_TIMEOUT)
        .simple_bind(&cfg.bind_dn, &cfg.bind_password)
        .await
        .and_then(|result| result.success())
        .map_err(|_| unavailable())?;
    let options = SearchOptions::new().sizelimit(2).timelimit(5);
    let filter = search_filter(cfg.user_attr, username);
    let (entries, _) = ldap
        .with_timeout(STEP_TIMEOUT)
        .with_search_options(options)
        .search(&cfg.base_dn, Scope::Subtree, &filter, vec!["memberOf"])
        .await
        .and_then(|result| result.success())
        .map_err(|_| denied())?;
    let [entry] = entries.try_into().map_err(|_| denied())?;
    let entry = SearchEntry::construct(entry);
    let user = principal(&entry, &cfg.group_dn).ok_or_else(denied)?;

    ldap.with_timeout(STEP_TIMEOUT)
        .simple_bind(&entry.dn, password)
        .await
        .and_then(|result| result.success())
        .map_err(|_| denied())?;
    Ok(user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bare_ldaps_host_is_accepted() {
        assert!(ldaps_url("ldaps://directory.example:636").is_some());
        for invalid in [
            "ldap://directory.example",
            "ldaps://",
            "ldaps://user:pass@directory.example",
            "ldaps://directory.example/dc=example",
            "ldaps://directory.example?other",
            "ldaps://directory.example#other",
        ] {
            assert!(ldaps_url(invalid).is_none());
        }
    }

    #[test]
    fn filter_encodes_directory_metacharacters_as_literals() {
        assert_eq!(search_filter("uid", "a*b"), r"(uid=a\2ab)");
    }

    #[test]
    fn directory_group_is_required_and_cannot_grant_admin() {
        let group = "CN=Operators,DC=example";
        let denied_entry = SearchEntry {
            dn: "CN=Sample,DC=example".into(),
            attrs: Default::default(),
            bin_attrs: Default::default(),
        };
        assert!(principal(&denied_entry, group).is_none());
        let mut allowed_entry = denied_entry;
        allowed_entry
            .attrs
            .insert("memberOf".into(), vec![group.into()]);
        let Some(Principal::User { id, role }) = principal(&allowed_entry, group) else {
            panic!("expected directory operator");
        };
        assert_eq!(id, "ldap:CN=Sample,DC=example");
        assert_ne!(role.name, "admin");
        assert_eq!(role.permissions.len(), 4);
    }
}
