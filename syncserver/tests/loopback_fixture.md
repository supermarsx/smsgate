# Disposable syncserver loopback fixture

This starts a specified local syncserver binary with a temporary config and
store, bound only to IPv4 loopback. It creates unique temporary credentials
and synthetic plain-text messages. It does not configure a phone, use a
live SMS stream, set up a public listener, or read a real account.

With Python 3.11+ and `websockets==16.0` installed in a local virtual
environment, run from the repository root:

```sh
python3 syncserver/tests/loopback_fixture.py --server-binary syncserver/target/debug/syncserver
```

The check signs in, verifies a restricted user's patched access is denied,
pairs a synthetic sender, checks 64 message deliveries over the real
local HTTP/WebSocket server, confirms deduplication and claim, reconnects
to see the claimed event, and verifies a revoked user session closes.
It measures ingest request start through matching WebSocket receive,
including wait for HTTP response. This is a local sequential fixture with
an in-memory hot store, not mobile, browser-UI, Redis, or WAN performance.
