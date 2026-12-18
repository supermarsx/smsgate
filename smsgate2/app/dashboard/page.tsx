"use client";

/**
 * @fileoverview Dashboard streaming view for events, presence, and metrics.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ProtectedShell } from "../../components/protected-shell";
import { useSession } from "../../components/session-provider";
import { formatLatency, WsClient } from "../../lib/ws";
import type { Event, PresenceUpdate } from "../../lib/contracts";
import { listEvents, updateEventState } from "../../lib/rest";
import { useConfig } from "../../components/config-provider";
import { useStatus } from "../../components/status-context";
import { getTranslations, useLocale } from "../../lib/i18n";
import { mapWsErrorKey } from "../../lib/status";
import { appConfig } from "../../lib/config";
import { useClock } from "../../lib/use-clock";

/**
 * Dashboard streaming view: realtime events feed, presence, and metrics.
 * @returns Dashboard page element.
 */
export default function DashboardPage() {
  const { session } = useSession();
  const { refresh: refreshConfig } = useConfig();
  const { setStatus, addLog } = useStatus();
  const locale = useLocale();
  const now = useClock();
  const addLogRef = useRef(addLog);
  const setStatusRef = useRef(setStatus);
  useEffect(() => {
    addLogRef.current = addLog;
  }, [addLog]);
  useEffect(() => {
    setStatusRef.current = setStatus;
  }, [setStatus]);
  const t = useMemo(() => {
    const dict = getTranslations(locale);
    return (key: string, fallback: string) => dict[key] ?? fallback;
  }, [locale]);
  const [events, setEvents] = useState<Event[]>([]);
  const [presence, setPresence] = useState<Record<string, PresenceUpdate>>({});
  const [connected, setConnected] = useState(false);
  const [lastError, setLastError] = useState<string | undefined>();
  const [loadingPage, setLoadingPage] = useState(false);
  const [hasMore, setHasMore] = useState(true);
  const [actionError, setActionError] = useState<string | null>(null);
  const [filterNumber, setFilterNumber] = useState<string>("__all__");
  const [timeRange, setTimeRange] = useState<"all" | "1h" | "24h">("all");
  const clientRef = useRef<WsClient | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const SNAPSHOT_KEY = "smsgate2_snapshot";
  const [copyHint, setCopyHint] = useState<string | null>(null);
  const friendlyLastError = useMemo(() => {
    const key = mapWsErrorKey(lastError ?? undefined);
    if (key) return t(key, lastError ?? key);
    return lastError;
  }, [lastError, t]);
  const routeAllowed = appConfig.limits?.routes?.dashboard ?? true;
  const realtimeAllowed = appConfig.limits?.realtime?.enabled ?? true;

  const orderedEvents = useMemo(() => {
    const filtered = filterNumber === "__all__" ? events : events.filter((ev) => ev.number === filterNumber);
    const cutoff =
      now && timeRange !== "all" ? now - (timeRange === "1h" ? 1 : 24) * 60 * 60 * 1000 : null;
    const timeFiltered = cutoff ? filtered.filter((ev) => Date.parse(ev.createdAt) >= cutoff) : filtered;
    return timeFiltered.slice().sort((a, b) => (a.createdAt > b.createdAt ? -1 : 1));
  }, [events, filterNumber, now, timeRange]);

  useEffect(() => {
    if (!session || !realtimeAllowed) return;
    const client = new WsClient(session, {
      numbers: session.user.numbers,
      onConfigUpdate: () => refreshConfig(),
      log: (type, detail) => addLogRef.current({ ts: Date.now(), type, detail })
    });
    clientRef.current = client;
    const unsubscribe = client.subscribe((state) => {
      setEvents(state.events);
      setPresence(state.presence);
      const deviceRtts = Object.values(state.presence)
        .map((p) => p.rttMs)
        .filter((rtt): rtt is number => typeof rtt === "number");
      setConnected(state.connected);
      setLastError(state.lastError);
      setHasMore(true);
      setStatusRef.current({
        connected: state.connected,
        ingestLatency: formatLatency(state.metrics),
        clientRtt: state.clientRttMs ? `${state.clientRttMs} ms` : "-",
        deviceRtt: deviceRtts.length ? `${Math.min(...deviceRtts)} ms` : "-",
        devicesOnline: Object.values(state.presence).filter((p) => p.state === "online").length,
        lastError: state.lastError,
        wsErrors: state.wsErrors ?? 0,
        reconnects: state.reconnects ?? 0
      });
    });
    client.connect();
    return () => {
      unsubscribe();
      client.disconnect();
    };
  }, [session, refreshConfig, realtimeAllowed]);

  useEffect(() => {
    if (!session || realtimeAllowed) return;
    listEvents(session, { limit: 50 })
      .then((older) => setEvents(older))
      .catch(() => setLastError(t("dashboardRestFallback", "REST fallback failed")));
  }, [realtimeAllowed, session, t]);

  useEffect(() => {
    try {
      const raw = window.localStorage.getItem(SNAPSHOT_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw) as { events?: Event[]; presence?: Record<string, PresenceUpdate> };
      if (parsed.events?.length) setEvents(parsed.events);
      if (parsed.presence) setPresence(parsed.presence);
    } catch {
      // ignore cache errors
    }
  }, []);

  useEffect(() => {
    try {
      window.localStorage.setItem(SNAPSHOT_KEY, JSON.stringify({ events, presence }));
    } catch {
      // ignore
    }
  }, [events, presence]);

  const loadOlder = useCallback(async () => {
    if (!session) return;
    if (loadingPage) return;
    setLoadingPage(true);
    const oldest = orderedEvents[orderedEvents.length - 1];
    if (connected && clientRef.current) {
      clientRef.current.requestPage(oldest?.id, 25);
      setLoadingPage(false);
      return;
    }
    try {
      const older = await listEvents(session, { before: oldest?.id, limit: 25 });
      if (!older.length) setHasMore(false);
      setEvents((prev) => [...prev, ...older]);
    } catch {
      setLastError(t("dashboardRestFallback", "REST fallback failed"));
    } finally {
      setLoadingPage(false);
    }
  }, [connected, loadingPage, orderedEvents, session, t]);

  useEffect(() => {
    const target = scrollRef.current;
    if (!target) return;
    const el = target;
    function onScroll() {
      if (loadingPage || !hasMore) return;
      const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
      if (nearBottom) loadOlder();
    }
    el.addEventListener("scroll", onScroll);
    return () => el.removeEventListener("scroll", onScroll);
  }, [hasMore, loadOlder, loadingPage]);

  async function handleStateChange(id: string, state: "claimed" | "verified" | "rejected") {
    if (!session) return;
    setActionError(null);
    try {
      const updated = await updateEventState(session, id, state);
      setEvents((prev) => prev.map((e) => (e.id === id ? updated : e)));
    } catch (err) {
      setActionError((err as Error).message);
    }
  }

  function extractCodes(evt: Event): string[] {
    const codes: string[] = [];
    if (evt.parsedCode) codes.push(evt.parsedCode);
    const numeric = Array.from(evt.content.matchAll(/\b\d{4,10}\b/g)).map((m) => m[0]);
    const alnum = Array.from(evt.content.matchAll(/\b[A-Za-z0-9]{6,12}\b/g)).map((m) => m[0]);
    [...numeric, ...alnum].forEach((c) => {
      if (!codes.includes(c)) codes.push(c);
    });
    return codes.slice(0, 5);
  }

  async function handleCopy(code: string) {
    try {
      await navigator.clipboard.writeText(code);
      setCopyHint(`Copied "${code}"`);
      setTimeout(() => setCopyHint(null), 1500);
    } catch {
      setCopyHint(null);
    }
  }

  if (!session) return null;
  if (!routeAllowed) {
    return (
      <ProtectedShell>
        <div className="gg-panel">
          <div className="gg-panel__header">
            <div className="gg-pill">{t("navDashboard", "Dashboard")}</div>
            <h1 className="gg-title">{t("accessBlocked", "Access disabled by configuration.")}</h1>
          </div>
          <p className="gg-subtitle">{t("reconnectingBanner", "Realtime is disabled by policy.")}</p>
        </div>
      </ProtectedShell>
    );
  }

  return (
    <ProtectedShell>
      <div className="gg-panel">
        <div className="gg-panel__header">
          <div className="gg-pill">{t("dashboardTitle", "Dashboard")}</div>
          <h1 className="gg-title">{t("dashboardSubtitle", "Realtime feed")}</h1>
          <p className="gg-subtitle">
            {t("dashboardDescription", "Streaming snapshot + new events with presence/latency chips.")}
          </p>
        </div>
        {actionError && (
          <div className="login-error">
            {t("dashboardActionFailed", "Action failed")}: {actionError}
          </div>
        )}
        <section className="gg-section dashboard-grid">
          <div className="feed">
            <div className="feed-head">
              <span className={`status-dot ${connected ? "ok" : "warn"}`} />
              <span>{connected ? t("connected", "Connected") : t("reconnecting", "Reconnecting...")}</span>
              {friendlyLastError && (
                <span className="muted">
                  {t("dashboardLastError", "Last error")}: {friendlyLastError}
                </span>
              )}
            </div>
            <div className="filters-inline">
              <div className="filter-group">
                <label htmlFor="number-filter" className="gg-label">
                  {t("dashboardFilterNumber", "Filter by number")}
                </label>
                <select
                  id="number-filter"
                  className="gg-select"
                  value={filterNumber}
                  onChange={(e) => setFilterNumber(e.target.value)}
                >
                  <option value="__all__">{t("dashboardAllNumbers", "All numbers")}</option>
                  {(session.user.numbers ?? []).map((num) => (
                    <option key={num} value={num}>
                      {num}
                    </option>
                  ))}
                </select>
              </div>
              <div className="filter-group">
                <label htmlFor="time-filter" className="gg-label">
                  {t("timeWindow", "Time window")}
                </label>
                <select
                  id="time-filter"
                  className="gg-select"
                  value={timeRange}
                  onChange={(e) => setTimeRange(e.target.value as "all" | "1h" | "24h")}
                >
                  <option value="all">{t("all", "All")}</option>
                  <option value="1h">{t("lastHour", "Last hour")}</option>
                  <option value="24h">{t("last24h", "Last 24h")}</option>
                </select>
              </div>
            </div>
            <div className="phone-mock">
              <div className="phone-mock__screen" ref={scrollRef}>
                {orderedEvents.map((evt) => (
                  <div key={evt.id} className={`msg-row state-${evt.state}`}>
                    <div className="msg-meta">
                      <span className="msg-number">{evt.number}</span>
                      <span className="msg-time">{new Date(evt.createdAt).toLocaleTimeString()}</span>
                    </div>
                    <div className="msg-body">
                      {evt.contactName && <span className="msg-contact">{evt.contactName} • </span>}
                      {evt.content}
                    </div>
                    <div className="msg-actions">
                      <span className={`msg-pill state-${evt.state}`}>{evt.state}</span>
                      {evt.claimedBy && evt.state === "claimed" && (
                        <span className="muted small">
                          {t("dashboardClaimedBy", "Claimed by")} {evt.claimedBy}
                          {evt.claimedAt ? ` @ ${new Date(evt.claimedAt).toLocaleTimeString()}` : ""}
                        </span>
                      )}
                      <div className="msg-tags">
                        <span className="badge neutral">
                          {t("dashboardDevice", "Device")}: {evt.deviceId ?? "-"}
                        </span>
                        <span className="badge neutral">
                          {t("dashboardLatency", "Latency")}:{" "}
                          {evt.latencyMs !== undefined ? `${evt.latencyMs} ms` : "-"}
                        </span>
                      </div>
                      {(() => {
                        const codes = extractCodes(evt);
                        if (!codes.length) return null;
                        const primary = codes[0];
                        return (
                          <div className="code-actions">
                            <button className="ghost strong" onClick={() => handleCopy(primary)}>
                              {t("dashboardCopyCode", "Copy")}
                              {primary ? ` "${primary}"` : ""}
                            </button>
                            {codes.length > 1 && (
                              <select
                                className="gg-select"
                                onChange={(e) => handleCopy(e.target.value)}
                                defaultValue={primary}
                              >
                                {codes.map((c) => (
                                  <option key={c} value={c}>
                                    {c}
                                  </option>
                                ))}
                              </select>
                            )}
                          </div>
                        );
                      })()}
                      <div className="actions">
                        <button className="ghost" onClick={() => handleStateChange(evt.id, "claimed")}>
                          {t("dashboardClaim", "Claim")}
                        </button>
                        <button className="ghost" onClick={() => handleStateChange(evt.id, "verified")}>
                          {t("dashboardVerify", "Verify")}
                        </button>
                        <button className="ghost" onClick={() => handleStateChange(evt.id, "rejected")}>
                          {t("dashboardReject", "Reject")}
                        </button>
                      </div>
                    </div>
                  </div>
                ))}
                {orderedEvents.length === 0 && (
                  <div className="muted">{t("dashboardWaiting", "Waiting for snapshot...")}</div>
                )}
                {loadingPage && <div className="muted">{t("dashboardLoadingOlder", "Loading older…")}</div>}
                {!hasMore && <div className="muted">{t("dashboardEnd", "End of history")}</div>}
                {copyHint && <div className="muted small">{copyHint}</div>}
              </div>
            </div>
          </div>
          <div className="side">
            <div className="metric-card">
              <div className="gg-label">{t("dashboardPresence", "Presence")}</div>
              <div className="presence-list">
                {Object.values(presence).map((p) => (
                  <div key={p.deviceId} className="presence-row">
                    <span className={`status-dot ${p.state === "online" ? "ok" : "warn"}`} />
                    <span>{p.deviceId}</span>
                    {p.rttMs && <span className="muted">{p.rttMs} ms</span>}
                  </div>
                ))}
                {Object.keys(presence).length === 0 && (
                  <div className="muted">{t("dashboardNoDevices", "No devices yet")}</div>
                )}
              </div>
            </div>
          </div>
        </section>
      </div>
    </ProtectedShell>
  );
}
