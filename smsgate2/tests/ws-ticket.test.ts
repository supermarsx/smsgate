import { afterEach, describe, expect, it, vi } from "vitest";
import { WsClient } from "../lib/ws";
import { http } from "../lib/http";
import type { Session } from "../lib/auth";

vi.mock("../lib/config", () => ({
  appConfig: { apiBaseUrl: "https://dashboard.example.test/api/v1" },
  wsUrl: () => "wss://dashboard.example.test/api/v1/ws"
}));
vi.mock("../lib/http", () => ({ http: vi.fn() }));

const session: Session = {
  accessToken: "fixture-session-bearer",
  expiresAt: Number.MAX_SAFE_INTEGER,
  user: { id: "fixture", name: "Fixture", role: "manager", authMode: "oauth" }
};

class Socket {
  static OPEN = 1;
  static CONNECTING = 0;
  static targets: string[] = [];
  readyState = Socket.CONNECTING;
  onclose: null | (() => void) = null;

  constructor(url: string) {
    Socket.targets.push(url);
  }
  close() {
    this.onclose?.();
  }
}

afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
  Socket.targets = [];
});

describe("browser WebSocket ticket admission", () => {
  it("uses a ticket URL without the session bearer and ignores duplicate connect while pending", async () => {
    vi.stubGlobal("WebSocket", Socket);
    const ticket = "b".repeat(64);
    vi.mocked(http).mockResolvedValue({ ticket });
    const ws = new WsClient(session);
    try {
      ws.connect();
      ws.connect();
      await vi.waitFor(() => expect(Socket.targets).toHaveLength(1));
      expect(http).toHaveBeenCalledTimes(1);
      expect(http).toHaveBeenCalledWith(session, "/ws/ticket", expect.objectContaining({ method: "POST" }));
      const url = new URL(Socket.targets[0]);
      expect(url.searchParams.get("ticket")).toBe(ticket);
      expect(url.searchParams.has("token")).toBe(false);
      expect(url.toString()).not.toContain(session.accessToken);
    } finally {
      ws.disconnect();
    }
  });

  it("does not open a stale WebSocket after cleanup cancels a late ticket response", async () => {
    vi.stubGlobal("WebSocket", Socket);
    let resolve!: (value: { ticket: string }) => void;
    vi.mocked(http).mockImplementation(
      () =>
        new Promise((accept) => {
          resolve = accept as typeof resolve;
        })
    );
    const ws = new WsClient(session);
    ws.connect();
    expect(http).toHaveBeenCalledTimes(1);
    ws.disconnect();
    resolve({ ticket: "c".repeat(64) });
    await Promise.resolve();
    await Promise.resolve();
    expect(Socket.targets).toHaveLength(0);
  });
});
