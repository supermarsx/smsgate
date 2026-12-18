# SMSGate architecture

SMSGate connects managed Android relay devices to a self-hosted server and an operator dashboard. The Android app captures inbound SMS on devices authorized for that purpose. The web dashboard does not capture SMS itself. The diagram describes component responsibilities, not a claim that every optional mode is production-ready.

[Release and package guide](release-guide.md) · [API](api.md) · [Operations](runbooks-syncserver.md) · [Android permissions](smsrelay3-permissions.md)

## System map

```mermaid
flowchart LR
    subgraph Device["Managed Android device"]
        Receiver["smsrelay3<br/>SMS receiver"]
        Queue[("Room outbox")]
        Worker["Relay worker"]
        Receiver --> Queue --> Worker
    end

    subgraph Service["Private service network"]
        Edge["TLS reverse proxy"]
        API["syncserver<br/>ingest · pairing · REST · WebSocket"]
        Hot[("Redis hot store")]
        DB[("Configured persistent store")]
        Edge --> API
        API --> Hot
        API --> DB
    end

    subgraph Staff["Authorized operator"]
        Web["smsgate2<br/>dashboard and admin UI"]
        CLI["syncctl<br/>admin CLI"]
    end

    Worker -->|"HTTPS · device identity"| Edge
    Web <-->|"HTTPS / WSS · user session"| Edge
    CLI -->|"HTTPS · authorized admin session"| Edge
```

| Component | Source | Job |
| --- | --- | --- |
| Relay | [`smsrelay3/android`](../smsrelay3/android/) | Receives inbound SMS, queues pending events, reports device status, and submits events after pairing. |
| Server | [`syncserver`](../syncserver/) | Runs Axum APIs, authenticates devices and users, manages events and configuration, and fans out realtime updates. |
| Admin CLI | [`syncctl`](../syncserver/src/bin/syncctl.rs) | Calls the server's admin APIs. It does not open the database or act as a relay. |
| Database bootstrap | [`migrate`](../syncserver/src/bin/migrate.rs) | Initializes SQL storage through the server's persistence layer. It does not migrate a PostgreSQL engine between major versions. |
| Dashboard | [`smsgate2`](../smsgate2/) | Next.js operator interface: event feed, devices, configuration, and administrative views. It is not a native desktop executable. |

## Event and configuration paths

```mermaid
sequenceDiagram
    autonumber
    participant A as Android SMS receiver
    participant Q as Device outbox
    participant S as syncserver
    participant W as Authorized web dashboard

    A->>Q: Queue event on the managed device
    Q->>S: Send pending event over authenticated transport
    alt Server accepts event
        S-->>W: Fan out newly accepted events
        S-->>Q: Acknowledge the submission
    else Delivery fails or acknowledgment is missing
        Note over Q,S: Keep the record eligible for retry
    end

    W->>S: Update settings with authorized session
    S-->>Q: Device fetches updated configuration
```

The event flow is retryable, not an exactly-once guarantee. Check the [API reference](api.md) and [server spec](spec-syncserver.md) for wire details. Those specs also describe target behavior; a documented design is not the same as a feature verified in a release.

## Deployment boundaries

- **Separate device and human identity.** Provision managed devices individually. Use a scoped user session for the browser or `syncctl`. A staged identity provider integration is not a reason to enable it on an unverified deployment.
- **Terminate TLS at the public edge.** Use HTTPS/WSS for the dashboard, relay and admin connections. Keep PostgreSQL and Redis on a private network. The development Compose ports and credentials are not production defaults.
- **Verify actual storage.** Check [readiness and recovery](runbooks-syncserver.md) and verify that the expected persistence and hot store are in use. A healthy process or accepted synthetic event alone does not establish durable storage.
- **Treat messages and tokens as sensitive.** Restrict data access, limit retention, avoid logging credentials or message contents, and use synthetic data for smoke tests. If an installed version places session data in a WebSocket URL, configure the proxy and logging pipeline not to retain that query string.
- **Check what can ship.** Android is the only implemented relay platform. There is no iOS target or desktop relay executable in this repository. See the [release guide](release-guide.md#ios-and-desktop-relay) for the distinction.
