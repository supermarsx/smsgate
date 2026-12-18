/**
 * @fileoverview WebSocket client for realtime events, presence, and metrics.
 */

import { appConfig, wsUrl } from "./config";
import { http } from "./http";
import type {
  ClientToServer,
  ServerToClient,
  SnapshotPayload,
  Event,
  PresenceUpdate,
  MetricsUpdate
} from "./contracts";
import type { Session } from "./auth";

type PresenceStateValue = PresenceUpdate["state"];

function mapEvent(raw: any): Event {
  const state = (raw?.state ?? "new").toString().toLowerCase() as Event["state"];
  return {
    id: raw?.id ?? raw?.event_id ?? crypto.randomUUID(),
    number: raw?.number ?? raw?.number_e164 ?? raw?.e164 ?? "",
    contactName: raw?.contactName ?? raw?.contact_name,
    sender: raw?.sender,
    content: raw?.content ?? "",
    parsedCode: raw?.parsedCode ?? raw?.parsed_code,
    createdAt:
      raw?.server_received_at ??
      raw?.createdAt ??
      raw?.created_at ??
      raw?.device_received_at ??
      raw?.device_received_at_ms ??
      new Date().toISOString(),
    claimedBy: raw?.claimedBy ?? raw?.claimed_by,
    claimedAt: raw?.claimedAt ?? raw?.claimed_at,
    state,
    deviceId: raw?.deviceId ?? raw?.device_id,
    latencyMs: raw?.latencyMs ?? raw?.latency_ms
  };
}

function mapPresence(raw: any): PresenceUpdate {
  const state = (raw?.state ?? "offline").toString().toLowerCase() as PresenceStateValue;
  return {
    deviceId: raw?.deviceId ?? raw?.device_id ?? "",
    state,
    rttMs: raw?.rttMs ?? raw?.device_rtt_ms,
    lastHeartbeatAt: raw?.lastHeartbeatAt ?? raw?.last_heartbeat ?? raw?.last_heartbeat_at,
    simSlots: raw?.simSlots ?? raw?.sims,
    numbers: raw?.numbers,
    queueDepth: raw?.queueDepth ?? raw?.queue_depth
  };
}

function mapMetrics(raw: any): MetricsUpdate | undefined {
  if (!raw) return undefined;
  return {
    serverRttMs: raw.serverRttMs ?? raw.server_rtt_ms,
    deviceRttMs: raw.deviceRttMs ?? raw.device_rtt_ms,
    ingestToDashboardMs: raw.ingestToDashboardMs ?? raw.ingest_to_dashboard_ms
  };
}

function normalizeMessage(raw: any): ServerToClient | null {
  const typeRaw = (raw?.type ?? "").toString().toUpperCase();
  const data = raw?.data ?? raw?.payload ?? raw;
  switch (typeRaw) {
    case "WELCOME":
      return { type: "WELCOME" };
    case "SNAPSHOT": {
      const presence = Array.isArray(data?.presence) ? data.presence.map(mapPresence) : [];
      const events = Array.isArray(data?.events) ? data.events.map(mapEvent) : [];
      return { type: "SNAPSHOT", payload: { events, presence, metrics: mapMetrics(data?.metrics) } };
    }
    case "EVENT_NEW":
    case "EVENTNEW":
      return { type: "EVENT_NEW", payload: mapEvent(data?.event ?? data) };
    case "EVENT_UPDATE":
    case "EVENTUPDATE":
      return { type: "EVENT_UPDATE", payload: mapEvent(data?.event ?? data) };
    case "EVENT_PAGE":
    case "PAGE":
    case "PAGE_BEFORE":
    case "PAGEAFTER":
      return {
        type: "EVENT_PAGE",
        payload: Array.isArray(data?.events) ? data.events.map(mapEvent) : Array.isArray(data) ? data.map(mapEvent) : []
      };
    case "PRESENCE_UPDATE":
    case "PRESENCEUPDATE":
      return { type: "PRESENCE_UPDATE", payload: mapPresence(data) };
    case "METRICS_UPDATE":
      return { type: "METRICS_UPDATE", payload: mapMetrics(data) ?? {} };
    case "CONFIG_UPDATE":
    case "CONFIG_SNAPSHOT": {
      const cfg = data?.config ?? data;
      const modes: string[] = cfg?.auth_modes ?? cfg?.authModes ?? [];
      return {
        type: "CONFIG_UPDATE",
        payload: {
          version: String(cfg?.version ?? cfg?.last_updated_at ?? "0"),
          authModes: {
            oauth: modes.includes("oauth"),
            simpleSignin: modes.includes("simple_signin"),
            domainSignin: modes.includes("domain_signin")
          }
        }
      };
    }
    case "CONTACT_UPDATE":
      return {
        type: "CONTACT_UPDATE",
        payload: {
          number: data?.number ?? data?.contact_id ?? data?.numbers?.[0] ?? "",
          contactName: data?.contactName ?? data?.name ?? data?.contact_name ?? ""
        }
      };
    case "DEGRADED":
      return { type: "ERROR", payload: data?.reason ?? "degraded" };
    case "ERROR":
      return { type: "ERROR", payload: data ?? "unknown error" };
    default:
      return null;
  }
}

/**
 * Live websocket state shared with subscribers.
 */
export type StreamState = {
  events: Event[];
  presence: Record<string, PresenceUpdate>;
  metrics?: MetricsUpdate;
  contacts?: Record<string, string>;
  connected: boolean;
  lastError?: string;
  cursor?: string;
  clientRttMs?: number;
  wsErrors?: number;
  reconnects?: number;
};

type Listener = (state: StreamState) => void;

type LogFn = (type: string, detail?: string) => void;

/**
 * Thin websocket client with reconnection, ping, and snapshot handling.
 */
export class WsClient {
  private ws: WebSocket | null = null;
  private listeners = new Set<Listener>();
  private state: StreamState = {
    events: [],
    presence: {},
    contacts: {},
    connected: false
  };
  private reconnectAttempts = 0;
  private reconnectionTimer: number | null = null;
  private admission: AbortController | null = null;
  private disposed = false;
  private session: Session;
  private pingTimer: number | null = null;
  private visibilityPaused = false;
  private lastPingAt: number | null = null;
  private subscribedNumbers: string[] | undefined;
  private onConfigUpdate?: () => void;
  private wsErrors = 0;
  private reconnects = 0;
  private log?: LogFn;

  constructor(session: Session, opts?: { numbers?: string[]; onConfigUpdate?: () => void; log?: LogFn }) {
    this.session = session;
    this.subscribedNumbers = opts?.numbers;
    this.onConfigUpdate = opts?.onConfigUpdate;
    this.log = opts?.log;
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", this.handleVisibilityChange);
    }
  }

  /**
   * Subscribe to state updates; returns an unsubscribe function.
   * @returns Function to unregister the listener.
   */
  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    listener(this.state);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private emit(next: Partial<StreamState>) {
    this.state = { ...this.state, ...next };
    this.listeners.forEach((l) => l(this.state));
  }

  /**
   * Open (or reopen) the websocket connection respecting visibility and offline tokens.
   * @returns void
   */
  connect(): void {
    const offlineToken = this.session.accessToken.startsWith("offline-");
    if (offlineToken) {
      this.emit({ connected: false, lastError: "Offline mode: realtime disabled", wsErrors: this.wsErrors });
      this.log?.("ws_skip_offline");
      return;
    }
    if (this.visibilityPaused || this.disposed || this.admission) return;
    this.cancelReconnect();
    if (this.ws && (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING)) return;
    const admission = new AbortController();
    this.admission = admission;
    void this.openWithTicket(admission);
  }

  private async openWithTicket(admission: AbortController): Promise<void> {
    try {
      const url = new URL(wsUrl());
      const api = new URL(appConfig.apiBaseUrl, window.location.origin);
      if (window.location.protocol === "https:" && (url.protocol !== "wss:" || api.protocol !== "https:")) {
        throw new Error("Realtime requires HTTPS and a secure WebSocket");
      }
      const result = await http<{ ticket: string }>(this.session, "/ws/ticket", {
        method: "POST",
        cache: "no-store",
        signal: admission.signal
      });
      if (admission.signal.aborted || this.disposed || this.visibilityPaused || this.admission !== admission) return;
      if (typeof result?.ticket !== "string" || !/^[0-9a-f]{64}$/.test(result.ticket)) {
        throw new Error("Invalid realtime ticket");
      }
      url.searchParams.delete("token");
      url.searchParams.set("ticket", result.ticket);
      if (this.state.cursor) url.searchParams.set("resumeAfter", this.state.cursor);
      this.installSocket(new WebSocket(url.toString()));
    } catch (error) {
      if (admission.signal.aborted || this.disposed || this.admission !== admission) return;
      const status = (error as { status?: number }).status;
      this.wsErrors += 1;
      this.emit({
        connected: false,
        lastError:
          status === 401 || status === 403 ? "Realtime sign-in is unavailable" : "Could not open realtime connection",
        wsErrors: this.wsErrors
      });
      this.log?.("ws_admission_error");
      if (status !== 401 && status !== 403) this.scheduleReconnect();
    } finally {
      if (this.admission === admission) this.admission = null;
    }
  }

  private installSocket(socket: WebSocket): void {
    this.ws = socket;

    socket.onopen = () => {
      if (this.ws !== socket || this.disposed) return;
      this.reconnectAttempts = 0;
      this.emit({ connected: true, lastError: undefined });
      this.log?.("ws_open");
      this.send({ type: "SUBSCRIBE", payload: { numbers: this.subscribedNumbers } });
      this.startPing();
    };

    socket.onmessage = (event) => {
      if (this.ws !== socket || this.disposed) return;
      try {
        const parsed = JSON.parse(event.data);
        const data = normalizeMessage(parsed);
        if (!data) return;
        this.handleMessage(data);
        if (this.lastPingAt) {
          const rtt = Date.now() - this.lastPingAt;
          this.emit({ clientRttMs: rtt });
          this.lastPingAt = null;
        }
      } catch (err) {
        this.wsErrors += 1;
        this.log?.("ws_message_error", (err as Error).message);
        this.emit({ lastError: (err as Error).message, wsErrors: this.wsErrors });
      }
    };

    socket.onerror = () => {
      if (this.ws !== socket || this.disposed) return;
      this.wsErrors += 1;
      this.log?.("ws_error");
      this.emit({ lastError: "WebSocket error", wsErrors: this.wsErrors });
    };

    socket.onclose = () => {
      if (this.ws !== socket || this.disposed) return;
      this.ws = null;
      this.emit({ connected: false });
      if (this.pingTimer) window.clearInterval(this.pingTimer);
      this.reconnects += 1;
      this.log?.("ws_close");
      this.emit({ reconnects: this.reconnects });
      this.scheduleReconnect();
    };
  }

  /**
   * Close the websocket and remove listeners.
   * @returns void
   */
  disconnect(): void {
    this.disposed = true;
    this.admission?.abort();
    this.admission = null;
    this.cancelReconnect();
    if (this.ws) {
      this.ws.onclose = null;
      this.ws.close();
    }
    if (this.pingTimer) window.clearInterval(this.pingTimer);
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.handleVisibilityChange);
    }
    this.ws = null;
  }

  /**
   * Request a historical page of events.
   * @returns void
   */
  requestPage(before?: string, limit = 25): void {
    if (before) {
      this.sendRaw({ type: "PageBefore", data: { anchor_id: before, limit } });
    }
    this.send({ type: "PAGE", payload: { before, limit } });
  }

  /**
   * Update subscribed numbers on the active connection.
   * @returns void
   */
  updateSubscription(numbers?: string[]) {
    this.subscribedNumbers = numbers;
    this.send({ type: "SUBSCRIBE", payload: { numbers } });
  }

  private send(message: ClientToServer) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return;
    this.ws.send(JSON.stringify(message));
  }

  private sendRaw(message: Record<string, unknown>) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) return;
    this.ws.send(JSON.stringify(message));
  }

  private handleMessage(msg: ServerToClient) {
    switch (msg.type) {
      case "WELCOME":
        this.send({ type: "PING" });
        break;
      case "SNAPSHOT":
        this.applySnapshot(msg.payload);
        break;
      case "EVENT_NEW":
        this.emit({ events: [msg.payload, ...this.state.events], cursor: msg.payload.id });
        break;
      case "EVENT_UPDATE":
        this.emit({
          events: this.state.events.map((ev) => (ev.id === msg.payload.id ? msg.payload : ev))
        });
        break;
      case "EVENT_PAGE": {
        // Preserve order: existing newest -> oldest, append older items.
        const combined = [...this.state.events, ...msg.payload];
        this.emit({ events: combined });
        break;
      }
      case "PRESENCE_UPDATE":
        this.emit({
          presence: {
            ...this.state.presence,
            [msg.payload.deviceId]: msg.payload
          }
        });
        break;
      case "METRICS_UPDATE":
        this.emit({ metrics: msg.payload });
        break;
      case "CONTACT_UPDATE":
        this.emit({
          contacts: { ...(this.state.contacts ?? {}), [msg.payload.number]: msg.payload.contactName },
          events: this.state.events.map((ev) =>
            ev.number === msg.payload.number ? { ...ev, contactName: msg.payload.contactName } : ev
          )
        });
        break;
      case "SIM_UPDATE":
        // Map sim updates into presence store if available
        if (msg.payload?.deviceId) {
          const existing = this.state.presence[msg.payload.deviceId] ?? {
            deviceId: msg.payload.deviceId,
            state: "online"
          };
          this.emit({
            presence: {
              ...this.state.presence,
              [msg.payload.deviceId]: {
                ...existing,
                simSlots: msg.payload.sims?.map((s: any) => ({
                  slotId: s.slot_index ?? s.slotId ?? 0,
                  iccid: s.iccid,
                  msisdn: s.msisdn
                }))
              }
            }
          });
        }
        break;
      case "CONFIG_UPDATE":
        if (this.onConfigUpdate) this.onConfigUpdate();
        break;
      case "ERROR":
        this.emit({ lastError: msg.payload });
        break;
      default:
        break;
    }
  }

  private applySnapshot(payload: SnapshotPayload) {
    const presenceMap: Record<string, PresenceUpdate> = {};
    payload.presence.forEach((p) => {
      presenceMap[p.deviceId] = p;
    });
    this.emit({
      events: payload.events,
      presence: presenceMap,
      metrics: payload.metrics,
      cursor: payload.events[0]?.id ?? this.state.cursor
    });
  }

  private cancelReconnect(): void {
    if (this.reconnectionTimer !== null) window.clearTimeout(this.reconnectionTimer);
    this.reconnectionTimer = null;
  }

  private scheduleReconnect() {
    if (this.session.accessToken.startsWith("offline-")) {
      this.log?.("ws_skip_offline_reconnect");
      return;
    }
    if (this.visibilityPaused || this.disposed) return;
    this.cancelReconnect();
    this.reconnectAttempts += 1;
    const backoff = Math.min(30_000, 1000 * 2 ** this.reconnectAttempts);
    this.reconnectionTimer = window.setTimeout(() => {
      this.reconnectionTimer = null;
      this.connect();
    }, backoff);
    this.log?.("ws_reconnect", `attempt=${this.reconnectAttempts}`);
    this.emit({ reconnects: this.reconnects });
  }

  private startPing() {
    if (this.pingTimer) window.clearInterval(this.pingTimer);
    this.pingTimer = window.setInterval(() => {
      this.lastPingAt = Date.now();
      this.send({ type: "PING" });
    }, 15_000);
  }

  private handleVisibilityChange = () => {
    if (typeof document === "undefined") return;
    this.visibilityPaused = document.hidden;
    if (document.hidden) {
      this.admission?.abort();
      this.admission = null;
      this.cancelReconnect();
    }
    if (!document.hidden && !this.state.connected) {
      this.connect();
    }
  };
}

/**
 * Format ingest latency percentiles for display.
 * @returns Formatted latency string or dash when missing.
 */
export function formatLatency(metrics?: MetricsUpdate): string {
  if (!metrics?.ingestToDashboardMs) return String.fromCharCode(45);
  const { p50, p95 } = metrics.ingestToDashboardMs;
  if (p50 && p95) return `${p50}ms p50 / ${p95}ms p95`;
  if (p50) return `${p50}ms p50`;
  if (p95) return `${p95}ms p95`;
  return String.fromCharCode(45);
}
