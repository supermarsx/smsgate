# syncserver runbooks

## What the Redis recovery fixture proves

The [isolated recovery run](https://github.com/supermarsx/smsgate/actions/runs/50228179511/job/154911624005)
uses generated plaintext markers and a disposable authenticated Redis 7.4 container bound to loopback.
It checks that a WebSocket reconnect after a syncserver restart sees the existing claim and all
12 concurrent arrivals. It then verifies that all 76 records have identical ordered contents
after both an abrupt Redis process stop and a graceful Redis restart. A [follow-up run](https://github.com/supermarsx/smsgate/actions/runs/50243866197/job/154962659968) also confirms that a controlled write denial returns 503 without fanout, followed by a successful identical retry; all 77 records survived both restarts. This fixture uses
append-only persistence with `appendfsync always` and reuses the same disposable storage volume.

This does **not** validate the default Compose configuration, host or filesystem failure,
volume replacement, backup restore, failover, or a physical phone. Its short localhost timing
also does not establish a production latency target or the best persistence policy.

Treat the checked-in Compose file as development-only. It exposes database and Redis ports
and does not configure the persistence policy from this test. Before a real deployment, keep
database and Redis listeners off public networks, use deployment-specific credentials,
choose and document a persistence policy and retention window, and verify recovery with
synthetic messages in an isolated environment. Never put real message contents or credentials
into CI logs or diagnostic fixtures.

## Redis outage fallback and recovery
- **Detect**: `/readyz` exposes `hot_store` = pending. WS clients also receive `Degraded` notice.
- **Fallback at startup only**: if Redis cannot be initialized at startup, the service can choose the in-memory store. An already-running server does not switch stores when Redis becomes unavailable.
- **Do not treat ingest success as a recovery check**: the previous implementation could discard Redis storage errors while accepting and broadcasting an event. The staged ingest path returns a retryable 503 if it observes the append fail, and does not broadcast that failed event. A batch can have accepted earlier events before a failure; this is not a transactional batch or an exactly-once guarantee. Verify the expected synthetic event on reconnect and in the selected store.
- **During outage**: keep syncserver up if it started with the memory fallback; restarting it discards in-memory events. For a Redis-backed instance, investigate storage before relying on live traffic or HTTP success counts.
- **Recovery**:
  1. Restore Redis availability.
  2. Restart syncserver (or roll a deploy) to rebind Redis. `/readyz` should show `hot_store=ok`.
  3. Verify WS degraded notice disappears on new connections; confirm paging functions across reconnect.
- **Migration back to Redis**: if you ran long on memory, only new events will live in Redis after restart; there is no backfill. Communicate to operators that only recent events remain.

## Hot-store migration back to Redis (planned maintenance)
- **Prepare**: Announce maintenance window; ensure devices can buffer briefly.
- **Steps**:
  1. Set `HOT_STORE_MODE=redis` (or config) pointing at the new Redis.
  2. Run a rolling restart; verify `/readyz` shows `hot_store=ok`.
  3. Validate ingest + WS paging using a test device.
- **Rollback**: switch `HOT_STORE_MODE=memory`, restart, and accept loss of historical pages during rollback window.

## Database migration / seeding
- Use the bundled tool: `cargo run --bin migrate` (or built binary `syncserver-migrate`) after updating config/env for DB URL/path.
- For JSON DB: tool is a no-op.
- For SQL (sqlite/postgres/mysql): tool will connect and ensure `events`, `audit_log`, and `login_events` tables exist. It is idempotent.
- Run before first boot or during deploys after DB schema changes.

## Cutover/compatibility with smsgate2/smsrelay3
- **Minimum versions**: requires smsgate2 supporting `CONFIG_UPDATE`, `EVENT_UPDATE`, `SIM_*`, and `CONFIG_SNAPSHOT` WS messages; smsrelay3 must send `device_id` + bearer token headers and optional `sims` in heartbeat payload.
- **Rolling cutover**: deploy syncserver, then upgrade smsgate2 frontends; smsrelay3 devices can be rotated gradually because pairing/device auth remains backward-compatible.
- **Config gating**: ensure roles/permissions in syncserver `config.json` align with smsgate2 UI expectations for auth modes and labels.

## Ops validation checklist (post-deploy)
- `/readyz` returns `ready` with storage/hot_store ok.
- `/metrics` exposes non-zero `syncserver_http_requests_total` and sane `syncserver_ws_connections`.
- Ingest a test SMS via `/api/v1/ingest`; observe `EVENT_NEW` on WS client and persistence in chosen backend.
- Heartbeat a device; presence should flip to `online`, metrics gauge should update RTT/queue depth, and SIM inventory should broadcast when provided.
