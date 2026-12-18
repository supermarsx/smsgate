import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";

import {
  saveSession,
  loadSession,
  clearSession,
  requestPasswordReset,
  loginSimple,
  loginDomain,
  refreshSession,
  logout,
  buildOAuthAuthorizeUrl,
  exchangeOAuthCode,
  sessionExpiresSoon,
  wsAuthHeaders
} from "../lib/auth";
import type { Session } from "../lib/auth";

// Mock config and smtp service dependencies
vi.mock("../lib/config", () => ({
  appConfig: { apiBaseUrl: "https://api.example/api/v1" },
  wsUrl: () => "ws://example/ws"
}));

const enqueueJob = vi.fn();
const smtpEnabledMock = vi.fn(() => true);
vi.mock("../lib/smtp-service", () => ({
  enqueueSmtpJob: (fn: any) => enqueueJob(fn),
  smtpEnabled: () => smtpEnabledMock()
}));

type FetchResponse = { ok: boolean; status: number; json: () => any; text: () => any };
const mockFetch = vi.fn<(url: string, options?: RequestInit) => Promise<FetchResponse>>();

global.fetch = mockFetch as any;

const baseSession: Session = {
  accessToken: "token",
  expiresAt: Date.now() + 120_000,
  user: {
    id: "u1",
    name: "Tester",
    role: "admin",
    authMode: "oauth"
  }
};

describe("auth storage helpers", () => {
  const session: Session = {
    accessToken: "token",
    expiresAt: Date.now() + 100_000,
    user: { id: "1", name: "Test", role: "admin", authMode: "oauth" }
  };

  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    vi.restoreAllMocks();
  });

  afterEach(() => {
    localStorage.clear();
    sessionStorage.clear();
  });

  it("saves and loads persistent session via localStorage", () => {
    saveSession(session, true);
    expect(loadSession()).toEqual(session);
  });

  it("saves session to sessionStorage when non-persistent", () => {
    saveSession(session, false);
    expect(sessionStorage.getItem("smsgate2_session_v1")).not.toBeNull();
  });

  it("clears sessions from both scopes", () => {
    saveSession(session, true);
    saveSession(session, false);
    clearSession();
    expect(loadSession()).toBeNull();
    expect(sessionStorage.getItem("smsgate2_session_v1")).toBeNull();
  });

  it("ignores malformed stored JSON", () => {
    localStorage.setItem("smsgate2_session_v1", "not-json");
    expect(loadSession()).toBeNull();
  });
});

describe("password reset and login flows", () => {
  beforeEach(() => {
    localStorage.clear();
    enqueueJob.mockReset();
    smtpEnabledMock.mockReturnValue(true);
    mockFetch.mockReset();
  });

  it("rejects password reset when SMTP disabled", async () => {
    smtpEnabledMock.mockReturnValue(false);
    const res = await requestPasswordReset("x@example.com");
    expect(res.ok).toBe(false);
    expect(res.message).toMatch(/SMTP disabled/i);
  });

  it("enqueues password reset when SMTP enabled", async () => {
    mockFetch.mockResolvedValue({ ok: true, status: 200, json: async () => ({}), text: async () => "" });
    enqueueJob.mockImplementation(async (fn) => fn());
    const res = await requestPasswordReset("x@example.com");
    expect(res.ok).toBe(true);
    expect(enqueueJob).toHaveBeenCalled();
  });

  it("handles simple login with password change requirement", async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ requiresPasswordChange: true, passwordChangeToken: "t" }),
      text: async () => ""
    });
    const res = await loginSimple("u", "p");
    expect(res.requiresPasswordChange).toBe(true);
    expect(res.session).toBeUndefined();
  });

  it("saves session on domain login", async () => {
    const session: Session = {
      accessToken: "t",
      expiresAt: Date.now() + 1000,
      user: { id: "1", name: "d", role: "manager", authMode: "domain_signin" }
    };
    mockFetch.mockResolvedValue({ ok: true, status: 200, json: async () => ({ session }), text: async () => "" });
    const res = await loginDomain("u", "p");
    const [url, options] = mockFetch.mock.lastCall!;
    expect(String(url)).toMatch(/\/api\/v1\/auth\/domain_signin$/);
    expect(String(url)).not.toContain("/api/v1/api/v1");
    expect(JSON.parse(String(options?.body))).toEqual({ mode: "domain_signin", username: "u", password: "p" });
    expect(res.session).toEqual(session);
    expect(loadSession()).toEqual(session);
  });
});

describe("refresh and logout", () => {
  const session: Session = {
    accessToken: "token",
    expiresAt: Date.now() + 1000,
    user: { id: "1", name: "Test", role: "admin", authMode: "oauth" }
  };

  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    mockFetch.mockReset();
  });

  it("clears session when refresh fails", async () => {
    mockFetch.mockResolvedValue({ ok: false, status: 401, json: async () => ({}), text: async () => "boom" });
    saveSession(session);
    const res = await refreshSession("r");
    expect(res).toBeNull();
    expect(loadSession()).toBeNull();
  });

  it("saves refreshed session on success", async () => {
    const refreshed = { ...session, accessToken: "new" };
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({ session: refreshed }),
      text: async () => ""
    });
    const res = await refreshSession("r");
    expect(res).toEqual(refreshed);
    expect(loadSession()).toEqual(refreshed);
  });

  it("best-effort logout even if API fails", async () => {
    mockFetch.mockResolvedValue({ ok: false, status: 500, json: async () => ({}), text: async () => "" });
    saveSession(session);
    await logout();
    expect(loadSession()).toBeNull();
  });
});

describe("oauth helpers", () => {
  beforeEach(() => {
    localStorage.clear();
    mockFetch.mockReset();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("uses the backend start response and keeps the private proof in the tab", async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({
        authorizationUrl: "https://id.example/authorize?code_challenge_method=S256",
        state: "state-1",
        browserProof: "private-1"
      }),
      text: async () => ""
    });
    expect(await buildOAuthAuthorizeUrl()).toContain("code_challenge_method=S256");
    expect(mockFetch.mock.lastCall?.[0]).toBe("https://api.example/api/v1/auth/oauth/start");
    expect(localStorage.getItem("smsgate2_oidc_transaction")).toBeNull();
    expect(sessionStorage.getItem("smsgate2_oidc_transaction")).toContain("private-1");
  });

  it("exchanges only the matching transaction once and keeps the session tab-local", async () => {
    sessionStorage.setItem(
      "smsgate2_oidc_transaction",
      JSON.stringify({ state: "state-2", browserProof: "private-2" })
    );
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      json: async () => ({
        session_token: "fixture-token",
        expires_at: new Date().toISOString(),
        user_id: "oidc:fixture",
        role: "manager"
      }),
      text: async () => ""
    });
    const res = await exchangeOAuthCode("code", "state-2");
    expect(res?.user.authMode).toBe("oauth");
    expect(res?.refreshToken).toBeUndefined();
    expect(JSON.parse(String(mockFetch.mock.lastCall?.[1]?.body))).toEqual({
      code: "code",
      state: "state-2",
      browserProof: "private-2"
    });
    expect(sessionStorage.getItem("smsgate2_oidc_transaction")).toBeNull();
    await expect(exchangeOAuthCode("code", "state-2")).rejects.toThrow(/transaction/i);
  });

  it("does not submit a callback for the wrong tab state", async () => {
    sessionStorage.setItem("smsgate2_oidc_transaction", JSON.stringify({ state: "expected", browserProof: "private" }));
    await expect(exchangeOAuthCode("code", "unexpected")).rejects.toThrow(/state/i);
    expect(mockFetch).not.toHaveBeenCalled();
    expect(sessionStorage.getItem("smsgate2_oidc_transaction")).toBeNull();
  });
});

describe("misc helpers", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    window.localStorage.clear();
    window.sessionStorage.clear();
  });

  it("detects soon-to-expire sessions", () => {
    expect(sessionExpiresSoon(baseSession, 10_000)).toBe(false);
    const expiring: Session = { ...baseSession, expiresAt: Date.now() + 1000 };
    expect(sessionExpiresSoon(expiring, 10_000)).toBe(true);
  });

  it("builds WS headers with auth + role", () => {
    const headers = wsAuthHeaders(baseSession);
    expect(headers.Authorization).toBe("Bearer token");
    expect(headers["X-Role"]).toBe("admin");
    expect(headers["X-WS-Endpoint"]).toBe("ws://example/ws");
  });

  it("returns empty headers when session missing", () => {
    expect(wsAuthHeaders(null)).toEqual({});
  });
});
