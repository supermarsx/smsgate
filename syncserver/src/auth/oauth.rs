//! Confidential-client OIDC code flow; no raw ID token sign-in.

use std::{
    collections::{HashMap, HashSet},
    env, io,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use openidconnect::{
    core::{
        CoreAuthenticationFlow, CoreClient, CoreClientAuthMethod, CoreJwsSigningAlgorithm,
        CoreProviderMetadata,
    },
    reqwest, AccessTokenHash, AsyncHttpClient, AuthType, AuthorizationCode, ClientId, ClientSecret,
    CsrfToken, EndpointMaybeSet, EndpointNotSet, EndpointSet, HttpRequest, IssuerUrl, Nonce,
    OAuth2TokenResponse, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, TokenResponse,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::{
    auth::{permissions, Principal, Role},
    error::AppError,
};

const TX_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING: usize = 256;
static PROVIDER_REQUESTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(8));
static PENDING: LazyLock<Mutex<HashMap<[u8; 32], Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
type Client = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

struct Settings {
    issuer: IssuerUrl,
    client_id: ClientId,
    client_secret: ClientSecret,
    redirect: RedirectUrl,
    subjects: HashSet<String>,
}

struct Pending {
    expires: Instant,
    csrf: CsrfToken,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OidcStart {
    authorization_url: String,
    state: String,
    browser_proof: String,
}

struct IdpHttp {
    client: reqwest::Client,
    issuer: reqwest::Url,
}

impl<'c> AsyncHttpClient<'c> for IdpHttp {
    type Error = io::Error;
    type Future = std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<openidconnect::HttpResponse, io::Error>>
                + Send
                + 'c,
        >,
    >;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let url = https_url(&request.uri().to_string());
            if !url.is_some_and(|url| url.origin() == self.issuer.origin()) {
                return Err(io::Error::other(
                    "OIDC endpoint outside configured issuer origin",
                ));
            }
            AsyncHttpClient::call(&self.client, request)
                .await
                .map_err(|_| io::Error::other("OIDC provider request failed"))
        })
    }
}

fn unavailable() -> AppError {
    AppError::Validation("SSO sign-in is unavailable".into())
}

fn denied() -> AppError {
    AppError::Validation("SSO sign-in could not be verified".into())
}

fn https_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    (url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

impl Settings {
    fn from_env() -> Result<Self, AppError> {
        fn required(name: &str) -> Result<String, AppError> {
            env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(unavailable)
        }
        let issuer = required("SYNC_OIDC_ISSUER")?;
        let redirect = required("SYNC_OIDC_REDIRECT_URI")?;
        let allowed_subjects = required("SYNC_OIDC_ALLOWED_SUBJECTS")?;
        if !https_url(&issuer).is_some_and(|url| url.query().is_none())
            || !https_url(&redirect).is_some_and(|url| url.query().is_none())
        {
            return Err(unavailable());
        }
        let subjects: HashSet<String> = allowed_subjects
            .split(',')
            .map(str::trim)
            .map(str::to_owned)
            .collect();
        if subjects.contains("") || subjects.len() > 1024 {
            return Err(unavailable());
        }
        Ok(Self {
            issuer: IssuerUrl::new(issuer).map_err(|_| unavailable())?,
            client_id: ClientId::new(required("SYNC_OIDC_CLIENT_ID")?),
            client_secret: ClientSecret::new(required("SYNC_OIDC_CLIENT_SECRET")?),
            redirect: RedirectUrl::new(redirect).map_err(|_| unavailable())?,
            subjects,
        })
    }

    fn http(&self) -> Result<IdpHttp, AppError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8));
        if let Some(path) = env::var_os("SYNC_OIDC_CA_PEM_FILE") {
            let pem = std::fs::read(path).map_err(|_| unavailable())?;
            if pem.len() > 131_072 {
                return Err(unavailable());
            }
            let ca = reqwest::Certificate::from_pem(&pem).map_err(|_| unavailable())?;
            builder = builder.add_root_certificate(ca);
        }
        Ok(IdpHttp {
            client: builder.build().map_err(|_| unavailable())?,
            issuer: self.issuer.url().clone(),
        })
    }

    async fn client(&self, http: &IdpHttp) -> Result<Client, AppError> {
        let metadata = CoreProviderMetadata::discover_async(self.issuer.clone(), http)
            .await
            .map_err(|_| unavailable())?;
        let trusted = |url: &reqwest::Url| {
            https_url(url.as_str())
                .is_some_and(|url| url.origin() == http.issuer.origin() && url.query().is_none())
        };
        if !trusted(metadata.authorization_endpoint().url())
            || !metadata
                .token_endpoint()
                .is_some_and(|url| trusted(url.url()))
        {
            return Err(unavailable());
        }
        let auth_type = match metadata.token_endpoint_auth_methods_supported() {
            None => AuthType::BasicAuth,
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretBasic) => {
                AuthType::BasicAuth
            }
            Some(methods) if methods.contains(&CoreClientAuthMethod::ClientSecretPost) => {
                AuthType::RequestBody
            }
            Some(_) => return Err(unavailable()),
        };
        Ok(CoreClient::from_provider_metadata(
            metadata,
            self.client_id.clone(),
            Some(self.client_secret.clone()),
        )
        .set_redirect_uri(self.redirect.clone())
        .set_auth_type(auth_type))
    }
}

pub fn validate_configuration() -> Result<(), AppError> {
    Settings::from_env()?.http().map(|_| ())
}

fn proof_key(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

fn consume(key: [u8; 32], state: &str) -> Result<Pending, AppError> {
    let mut pending = PENDING.lock().map_err(|_| unavailable())?;
    // Wrong state also consumes the matching private proof.
    let tx = pending.remove(&key).ok_or_else(denied)?;
    if tx.expires <= Instant::now() || tx.csrf.secret() != state {
        return Err(denied());
    }
    Ok(tx)
}

pub async fn begin() -> Result<OidcStart, AppError> {
    let _permit = PROVIDER_REQUESTS.try_acquire().map_err(|_| unavailable())?;
    let settings = Settings::from_env()?;
    let http = settings.http()?;
    let client = settings.client(&http).await?;
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    let (authorization_url, csrf, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(challenge)
        .url();
    let browser_proof = CsrfToken::new_random_len(32).secret().clone();
    let state = csrf.secret().clone();
    let mut pending = PENDING.lock().map_err(|_| unavailable())?;
    let now = Instant::now();
    pending.retain(|_, entry| entry.expires > now);
    if pending.len() >= MAX_PENDING {
        return Err(unavailable());
    }
    pending.insert(
        proof_key(&browser_proof),
        Pending {
            expires: now + TX_TTL,
            csrf,
            nonce,
            verifier,
        },
    );
    Ok(OidcStart {
        authorization_url: authorization_url.into(),
        state,
        browser_proof,
    })
}

fn approved_subject(settings: &Settings, subject: &str) -> Result<Principal, AppError> {
    if !settings.subjects.contains(subject) {
        return Err(denied());
    }
    let mut identity = Sha256::new();
    identity.update(settings.issuer.as_str().as_bytes());
    identity.update([0]);
    identity.update(subject.as_bytes());
    Ok(Principal::User {
        id: format!("oidc:{}", hex::encode(identity.finalize())),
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

pub async fn finish(
    code: String,
    state: &str,
    browser_proof: &str,
) -> Result<(Principal, chrono::DateTime<chrono::Utc>), AppError> {
    if code.is_empty()
        || code.len() > 8192
        || state.is_empty()
        || state.len() > 128
        || browser_proof.len() != 43
    {
        return Err(denied());
    }
    let tx = consume(proof_key(browser_proof), state)?;
    let _permit = PROVIDER_REQUESTS.try_acquire().map_err(|_| unavailable())?;
    let settings = Settings::from_env()?;
    let http = settings.http()?;
    let client = settings.client(&http).await?;
    let response = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|_| unavailable())?
        .set_pkce_verifier(tx.verifier)
        .request_async(&http)
        .await
        .map_err(|_| denied())?;
    let token = response.id_token().ok_or_else(denied)?;
    let verifier = client
        .id_token_verifier()
        .set_allowed_algs([CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256]);
    let claims = token.claims(&verifier, &tx.nonce).map_err(|_| denied())?;
    if claims.audiences().len() != 1
        || claims
            .authorized_party()
            .is_some_and(|party| party != &settings.client_id)
        || claims.issue_time() > chrono::Utc::now() + chrono::Duration::seconds(60)
    {
        return Err(denied());
    }
    if let Some(expected) = claims.access_token_hash() {
        let actual = AccessTokenHash::from_token(
            response.access_token(),
            token.signing_alg().map_err(|_| denied())?,
            token.signing_key(&verifier).map_err(|_| denied())?,
        )
        .map_err(|_| denied())?;
        if &actual != expected {
            return Err(denied());
        }
    }
    Ok((
        approved_subject(&settings, claims.subject().as_str())?,
        claims.expiration(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_with(ttl: Duration) -> ([u8; 32], String) {
        let (_, verifier) = PkceCodeChallenge::new_random_sha256();
        let private = CsrfToken::new_random_len(32);
        let csrf = CsrfToken::new_random();
        let key = proof_key(private.secret());
        let state = csrf.secret().clone();
        PENDING.lock().unwrap().insert(
            key,
            Pending {
                expires: Instant::now() + ttl,
                csrf,
                nonce: Nonce::new_random(),
                verifier,
            },
        );
        (key, state)
    }

    #[test]
    fn mismatch_expiry_and_replay_are_rejected() {
        let (key, state) = pending_with(TX_TTL);
        assert!(consume(key, &state).is_ok());
        assert!(consume(key, &state).is_err());
        let (key, state) = pending_with(TX_TTL);
        assert!(consume(key, "different-state").is_err());
        assert!(consume(key, &state).is_err());
        let (key, state) = pending_with(Duration::ZERO);
        assert!(consume(key, &state).is_err());
    }

    #[test]
    fn exact_subject_membership_yields_only_scoped_permissions() {
        let settings = Settings {
            issuer: IssuerUrl::new("https://id.example.test".into()).unwrap(),
            client_id: ClientId::new("example".into()),
            client_secret: ClientSecret::new("fixture-only".into()),
            redirect: RedirectUrl::new("https://app.example.test/login".into()).unwrap(),
            subjects: ["known".into()].into_iter().collect(),
        };
        assert!(approved_subject(&settings, "UNKNOWN").is_err());
        let Principal::User { id, role } = approved_subject(&settings, "known").unwrap() else {
            panic!("expected user");
        };
        assert!(id.starts_with("oidc:"));
        assert!(!id.ends_with("known"));
        assert_eq!(role.name, "manager");
        assert_eq!(role.permissions.len(), 4);
    }
}
