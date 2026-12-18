/**
 * @fileoverview Authentication helpers for smsgate2 UI (sessions, OAuth, PKCE, storage).
 */

import { appConfig, wsUrl } from "./config";
import { enqueueSmtpJob, smtpEnabled } from "./smtp-service";
import type { Locale } from "./i18n";

/**
 * Application role identifier. Server supplies concrete role values.
 */
export type Role = string;

/**
 * Authenticated user payload attached to a session.
 */
export type SessionUser = {
  id: string;
  name: string;
  email?: string;
  role: Role;
  authMode: "oauth" | "simple_signin" | "domain_signin";
  locale?: Locale;
  requires2fa?: boolean;
  requiresPasswordChange?: boolean;
  numbers?: string[];
};

/**
 * Session token container persisted locally and sent to the API/WS.
 */
export type Session = {
  accessToken: string;
  refreshToken?: string;
  expiresAt: number;
  user: SessionUser;
};

const STORAGE_KEY = "smsgate2_session_v1";
const OIDC_TRANSACTION_KEY = "smsgate2_oidc_transaction";

type SignInResult = { session?: Session; requires2fa?: boolean; error?: string };
type PasswordChangeResult = {
  session?: Session;
  error?: string;
  requires2fa?: boolean;
  requiresPasswordChange?: boolean;
};

/**
 * Internal helper for JSON API calls with common headers.
 * @returns Parsed JSON response.
 * @throws Error when the response is not ok.
 */
async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
  const res = await fetch(`${appConfig.apiBaseUrl}${path}`, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init.headers ?? {})
    },
    credentials: "include"
  });
  if (!res.ok) {
    const text = await res.text().catch(() => "");
    throw new Error(text || `Request failed: ${res.status}`);
  }
  return res.json() as Promise<T>;
}

/**
 * Persist a session to storage or clear it when null (synchronous, no crypto).
 * @param session Session to save; null clears both storage scopes.
 * @param persistent When true use localStorage, else sessionStorage.
 * @returns void
 */
export function saveSession(session: Session | null, persistent = true): void {
  if (typeof window === "undefined") return;
  if (!session) {
    window.localStorage.removeItem(STORAGE_KEY);
    return;
  }
  const target = persistent ? window.localStorage : window.sessionStorage;
  target.setItem(STORAGE_KEY, JSON.stringify(session));
}

/**
 * Load a session from sessionStorage or localStorage (synchronous).
 * @returns Session when present; null otherwise.
 */
export function loadSession(): Session | null {
  if (typeof window === "undefined") return null;
  const raw = window.sessionStorage.getItem(STORAGE_KEY) ?? window.localStorage.getItem(STORAGE_KEY);
  if (!raw) return null;
  try {
    return JSON.parse(raw) as Session;
  } catch {
    clearSession();
    return null;
  }
}

/**
 * Remove any stored session data from both storage scopes.
 * @returns void
 */
export function clearSession(): void {
  if (typeof window === "undefined") return;
  window.localStorage.removeItem(STORAGE_KEY);
  window.sessionStorage.removeItem(STORAGE_KEY);
}

/**
 * Ask the backend to send a password reset email when SMTP is enabled.
 * @returns Result indicating whether the request was accepted.
 */
export async function requestPasswordReset(email: string): Promise<{ ok: boolean; message?: string }> {
  if (!smtpEnabled()) {
    return { ok: false, message: "SMTP disabled in configuration" };
  }
  try {
    await enqueueSmtpJob(() =>
      apiFetch<void>("/auth/password/reset-request", { method: "POST", body: JSON.stringify({ email }) })
    );
    return { ok: true };
  } catch (err) {
    return { ok: false, message: (err as Error).message };
  }
}

/**
 * Update a password using a reset token or the current password.
 * @returns Result of the password change attempt.
 */
export async function changePassword(payload: {
  token?: string;
  username?: string;
  currentPassword?: string;
  newPassword: string;
  mfaCode?: string;
}): Promise<PasswordChangeResult> {
  try {
    const data = await apiFetch<PasswordChangeResult>("/auth/password/change", {
      method: "POST",
      body: JSON.stringify(payload)
    });
    if (data.session) saveSession(data.session, true);
    return data;
  } catch (err) {
    return { error: (err as Error).message };
  }
}

/**
 * Username/password login flow.
 * @returns Sign-in result including session or required actions.
 */
export async function loginSimple(
  username: string,
  password: string,
  mfaCode?: string
): Promise<SignInResult & { requiresPasswordChange?: boolean; passwordChangeToken?: string }> {
  try {
    const res = await apiFetch<any>("/auth/simple_signin", {
      method: "POST",
      body: JSON.stringify({ mode: "simple_signin", username, password, totp_code: mfaCode || undefined })
    });
    if (res.requiresPasswordChange) {
      return { requiresPasswordChange: true, passwordChangeToken: res.passwordChangeToken };
    }
    const session = normalizeSession(res, "simple_signin");
    if (session) saveSession(session, true);
    return { session };
  } catch (err) {
    return { error: (err as Error).message };
  }
}

/**
 * Domain login flow for AD/LDAP style auth.
 * @returns Sign-in result including session or required actions.
 */
export async function loginDomain(
  username: string,
  password: string
): Promise<SignInResult & { requiresPasswordChange?: boolean; passwordChangeToken?: string }> {
  try {
    const res = await apiFetch<any>("/auth/domain_signin", {
      method: "POST",
      body: JSON.stringify({ mode: "domain_signin", username, password })
    });
    if (res.requiresPasswordChange) {
      return { requiresPasswordChange: true, passwordChangeToken: res.passwordChangeToken };
    }
    const session = normalizeSession(res, "domain_signin");
    if (session) saveSession(session, true);
    return { session };
  } catch (err) {
    return { error: (err as Error).message };
  }
}

/**
 * Refresh an expiring session using a refresh token.
 * @returns Fresh session or null when refresh fails.
 */
export async function refreshSession(refreshToken: string): Promise<Session | null> {
  try {
    const data = await apiFetch<any>("/auth/refresh", {
      method: "POST",
      body: JSON.stringify({ session_token: refreshToken })
    });
    const session = normalizeSession(data, "simple_signin");
    if (session) saveSession(session, true);
    return session ?? null;
  } catch {
    clearSession();
    return null;
  }
}

/**
 * Clear local state and best-effort notify the backend of logout.
 * @returns void
 */
export async function logout(): Promise<void> {
  try {
    const session = loadSession();
    await apiFetch<void>("/auth/logout", {
      method: "POST",
      body: JSON.stringify({ session_token: session?.accessToken })
    });
  } catch {
    // ignore client-side logout failure
  }
  clearSession();
}

function normalizeSession(res: any, mode: SessionUser["authMode"]): Session | undefined {
  if (res?.session) return res.session as Session;
  if (res?.session_token && res?.user_id && res?.role && res?.expires_at) {
    return {
      accessToken: res.session_token,
      refreshToken: res.refresh_token ?? res.session_token,
      expiresAt: Date.parse(res.expires_at),
      user: {
        id: res.user_id,
        name: res.user_id,
        email: res.user_id,
        role: res.role,
        authMode: mode
      }
    };
  }
  return undefined;
}

type OidcStartResult = {
  authorizationUrl: string;
  state: string;
  browserProof: string;
};

function ensureSecureSsoServer(): void {
  const api = new URL(appConfig.apiBaseUrl);
  if (api.protocol !== "https:" || api.username || api.password) {
    throw new Error("SSO requires an HTTPS API endpoint");
  }
}

/** Ask syncserver for its pinned provider URL and bind the transaction to this tab. */
export async function buildOAuthAuthorizeUrl(): Promise<string> {
  ensureSecureSsoServer();
  discardOAuthTransaction();
  const result = await apiFetch<OidcStartResult>("/auth/oauth/start", { method: "POST" });
  const url = new URL(result.authorizationUrl);
  if (url.protocol !== "https:" || url.username || url.password || !result.state || !result.browserProof) {
    throw new Error("Invalid SSO transaction");
  }
  window.sessionStorage.setItem(
    OIDC_TRANSACTION_KEY,
    JSON.stringify({
      state: result.state,
      browserProof: result.browserProof
    })
  );
  return url.toString();
}

export function discardOAuthTransaction(): void {
  window.sessionStorage.removeItem(OIDC_TRANSACTION_KEY);
}

/** Send the one-use code and the tab's matching private proof to syncserver. */
export async function exchangeOAuthCode(code: string, state: string): Promise<Session | null> {
  ensureSecureSsoServer();
  const stored = window.sessionStorage.getItem(OIDC_TRANSACTION_KEY);
  discardOAuthTransaction();
  if (!stored) throw new Error("Missing SSO transaction");
  const pending = JSON.parse(stored) as Pick<OidcStartResult, "state" | "browserProof">;
  if (!state || state !== pending.state || !pending.browserProof) {
    throw new Error("SSO state mismatch");
  }
  const data = await apiFetch<unknown>("/auth/oauth/callback", {
    method: "POST",
    body: JSON.stringify({ code, state, browserProof: pending.browserProof })
  });
  const session = normalizeSession(data, "oauth");
  if (!session) return null;
  const sso = { ...session, refreshToken: undefined };
  saveSession(sso, false);
  return sso;
}

/**
 * True when a session is within the expiration threshold.
 * @returns Whether the session expires within the threshold.
 */
export function sessionExpiresSoon(session: Session, thresholdMs = 60_000): boolean {
  return session.expiresAt - Date.now() < thresholdMs;
}

/**
 * Compose headers for websocket auth handshakes.
 * @returns Header map including Authorization and role metadata.
 */
export function wsAuthHeaders(session: Session | null): Record<string, string> {
  if (!session) return {};
  return {
    Authorization: `Bearer ${session.accessToken}`,
    "X-Role": session.user.role,
    "X-Client": "smsgate2",
    "X-WS-Endpoint": wsUrl()
  };
}
