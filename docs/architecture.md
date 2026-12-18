# SMSGate architecture

SMSGate connects managed Android relay devices to a self-hosted server and an operator dashboard. The Android app captures inbound SMS on devices authorized for that purpose. Neither the web dashboard nor the separately tested native iPhone/iPad dashboard preview captures SMS. The diagram describes component responsibilities, not a claim that every optional mode is production-ready.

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

The [native iPhone/iPad preview](release-guide.md#ios-and-desktop-relay) is another operator client. It uses authenticated HTTPS for sign-in, listing and claiming events; the realtime browser path diagram above does not imply that iOS uses WebSocket fanout.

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
- **Verify actual storage.** Check [readiness and recovery](runbooks-syncserver.md) and verify that the expected persistence and hot store are in use. A healthy process or accepted synthetic event alone does not establish durable storage. The [opt-in PostgreSQL 19 / Redis 8 candidate](https://github.com/supermarsx/smsgate/tree/4e15b660) pins the container images separately from the baseline Compose file. Follow its deployment instructions only in a compatible test environment; it is not an in-place database upgrade or proof of a production deployment. Check the [service validation run](https://github.com/supermarsx/smsgate/actions/runs/50375645899) and [follow-up validation run](https://github.com/supermarsx/smsgate/actions/runs/50376855855) for exact results.
- **Treat messages and tokens as sensitive.** Restrict data access, limit retention, avoid logging credentials or message contents, and use synthetic data for smoke tests. If an installed version places session data in a WebSocket URL, configure the proxy and logging pipeline not to retain that query string.
- **Check what can ship.** Android is the only implemented relay platform. The iOS preview is an operator dashboard, not a relay. There is no native desktop relay executable in the release set. See the [release guide](release-guide.md#ios-and-desktop-relay) for the distinction.
