# syncserver environment and config keys

Runtime flags are read from `config/config.json` (see `syncserver/config/config.example.json`) with environment variable overrides. Defaults are shown in parentheses.

- `SYNC_CONFIG_PATH` (`config/config.json`): path to JSON config file loaded at startup.
- `SYNC_ENV` (`development`): environment tag (`development` | `production`).
- `SYNC_HOST` (`0.0.0.0`): interface to bind.
- `SYNC_PORT` (`8080`): HTTP/WS listen port.
- `SYNC_WS_SNAPSHOT_LIMIT` (`10`): initial events sent on `SNAPSHOT`.
- `SYNC_WS_MAX_CONNECTIONS` (`5000`): hard cap on concurrent WS clients.
- `SYNC_WS_PING_INTERVAL_MS` (`15000`): WS ping interval in milliseconds.
- `SYNC_INGEST_DEDUP_TTL_MS` (`60000`): TTL for ingest deduplication keys.
- `SYNC_HOTSTORE_CAPACITY` (`1000`): hot store ring buffer capacity for latest events.
- `SYNC_INGEST_MAX_BATCH` (`100`): maximum events accepted per ingest request.
- `SYNC_PRESENCE_ONLINE_MS` (`20000`): heartbeat age threshold for online state.
- `SYNC_PRESENCE_DEGRADED_MS` (`60000`): heartbeat age threshold for degraded state (beyond is offline).
- `SYNC_HOTSTORE` (`memory`): hot store backend (`memory` | `redis`).
- `SYNC_REDIS_URL` (required when `SYNC_HOTSTORE=redis`): Redis connection string.
- `SYNC_HOTSTORE_CAPACITY` (`1000`): hot store ring buffer capacity when using Redis/memory.
- `SYNC_DB_ADAPTER` (`json_db`): persistence backend (`json_db` | `sqlite` | `postgres` | `mysql`).
- `SYNC_DB_URL` (required for `postgres`/`mysql`; optional for `sqlite`): database connection string.
- `SYNC_DB_PATH` (`data/syncserver.json` when using `json_db`; optional for `sqlite`): file path for file-backed adapters.
- `SYNC_AUTH_MODES` (`simple_signin`): comma-separated list of enabled auth modes (`oauth`, `simple_signin`, `domain_signin`).
- `SYNC_AUTH_PASSWORD_PEPPER` (optional): pepper appended to passwords before hashing with Argon2.
- `SYNC_SESSION_TTL_SECS` (`86400`): session lifetime for issued user sessions.
- `SYNC_REQUIRE_ADMIN_TOTP` (`true`): require TOTP for admin logins when a secret is configured.
- `SYNC_SMTP_SERVER` / `SYNC_SMTP_PORT` (`587`) / `SYNC_SMTP_USERNAME` / `SYNC_SMTP_PASSWORD` / `SYNC_SMTP_FROM` / `SYNC_SMTP_USE_TLS` (`true`): password reset SMTP delivery.
- `SYNC_PRESENCE_ONLINE_MS` (`20000`): heartbeat threshold (ms) for online status.
- `SYNC_PRESENCE_DEGRADED_MS` (`60000`): heartbeat threshold (ms) for degraded status (above is offline).
- `SYNC_PAIRING_SESSION_TTL_SECS` (`600`): pairing session expiry in seconds.
- `SYNC_BOOTSTRAP_DEVICE_ID` / `SYNC_BOOTSTRAP_DEVICE_TOKEN` (optional): seed a bootstrap relay credential; `SYNC_BOOTSTRAP_DEVICE_NAME` adds a label and `SYNC_BOOTSTRAP_DEVICE_DISABLED=true` pre-disables it.
- `X-DEVICE-ID` + `Authorization: Bearer <token>`: required on ingest/presence endpoints; tokens are issued via pairing/bootstrap and must belong to an enabled device.
- Config PATCH writes back to `SYNC_CONFIG_PATH` (default `config/config.json`) and increments an in-memory version that is broadcast over WS.

Docker Compose defaults set `SYNC_PORT=4000`, point Redis/DB to local compose services, and mount `./syncserver/config` into `/app/config`.


## LDAP / Active Directory (staged)

Use `SYNC_AUTH_MODES=simple_signin,domain_signin`. The external mode cannot
start without valid connection settings. LDAP and OIDC are independent modes.

- `SYNC_LDAP_URL`: verified TLS endpoint, e.g. `ldaps://directory.example:636`.
  Install the directory's CA in the syncserver OS trust store. Plain LDAP,
  skip-verification, and arbitrary user-selected LDAP hosts are not supported.
- `SYNC_LDAP_BIND_DN` / `SYNC_LDAP_BIND_PASSWORD`: read-only directory search
  account. Supply the password through protected process environment, not the
  JSON configuration or dashboard. The user's password is used only to bind
  as the uniquely resolved directory entry.
- `SYNC_LDAP_BASE_DN`: restricted search subtree.
- `SYNC_LDAP_USER_ATTR`: `sAMAccountName` (default) or `uid`. Enter just that
  attribute's value in the login form; the connection is always the
  operator-configured directory.
- `SYNC_LDAP_ALLOWED_GROUP_DN`: exact direct `memberOf` DN returned by the
  directory. An authorized match grants the fixed, non-admin operator role
  (read/claim/verify events and read devices). Unknown or ambiguous users and
  nonmembers are denied. Nested group lookup is not implemented.

The staged integration requires a server-issued human session for protected
HTTP routes and `events.read` for the HTTP/WS event feed. Directory and OIDC
operator sessions do not grant contact access; custom roles that need it must
explicitly add `contacts.read` and/or `contacts.write`. This is a shared
event feed, not per-tenant isolation. Test against an approved representative
directory before claiming AD compatibility.


## OpenID Connect SSO (staged)

Keep local login available as an administrative recovery path. Enable
`oauth` in `SYNC_AUTH_MODES` only after deploying the bearer-only
authorization and route-permission prerequisites on the same revision.

For a **confidential web client** at the identity provider, register the
dashboard's HTTPS `/login` page as an exact redirect URI. Use authorization
code, S256 PKCE, and RS256 ID token signing. Set:

- `SYNC_OIDC_ISSUER`: the exact HTTPS OIDC issuer (including tenant path, if
  the provider uses one). Its authorization, token and JWKS endpoints must
  be on the issuer origin. Discovery and token exchange never follow redirects.
- `SYNC_OIDC_CLIENT_ID` and `SYNC_OIDC_CLIENT_SECRET`: the registered app's
  credentials. The secret is backend-only. The provider can advertise HTTP
  Basic or request-body client authentication.
- `SYNC_OIDC_REDIRECT_URI`: the exact registered callback, for example
  `https://dashboard.example/login`. The client cannot choose a redirect.
- `SYNC_OIDC_ALLOWED_SUBJECTS`: comma-separated **exact OIDC subject (sub)**
  values for this issuer/client. Human email, display name, arbitrary group
  claims and roles asserted by the browser do not grant access. A match grants
  the fixed non-admin operator role; all other subjects are denied.
- `SYNC_OIDC_CA_PEM_FILE` (optional): a readable PEM root for an internal IdP.
  It adds a trust anchor; it does not turn off hostname or certificate checks.

The dashboard API base must use HTTPS. Prefer proxying `/api/v1` on the same origin as the dashboard. Transactions expire after five minutes
and are single-use; the start and callback must reach the same server instance.
An application session cannot outlive the ID token or one hour, whichever comes
first, and a fresh provider sign-in is required rather than refresh. Nothing
requests an offline token or sends IdP tokens to the browser. SAML and nested
group/role mapping are not part of this implementation. Test the desired
provider and its tenant settings before rollout.

### Browser WebSocket admission ticket (staged follow-up)

The browser obtains a 20-second, single-use WebSocket upgrade ticket over the
Bearer-authenticated HTTPS `POST /api/v1/ws/ticket` route. The endpoint and
upgrade both require `events.read`; the underlying session is rechecked on
the socket, so expiry or revocation also ends the live stream. The browser
never puts its session bearer in the URL. Native callers can continue sending
Authorization on the upgrade. The old raw-bearer query is no longer accepted.

Put the dashboard, mint, and upgrade behind HTTPS/WSS and route the mint and
upgrade to the same server instance because tickets are in memory. Avoid
logging authorization headers, WebSocket query strings, and credentials even
though browser tickets expire quickly. This is a shared event feed, not tenant
isolation. Do not deploy the candidate without the authorization and actual
identity-provider checks.
