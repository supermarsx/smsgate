# Architecture

## How the parts fit

```mermaid
flowchart LR
  A["Android companion"] --> B["Syncserver"]
  B --> C["Web dashboard"]
  B --> D["iOS operator preview"]
```

**Reading the diagram:** syncserver is the shared service. The Android companion and operator clients are distinct applications; the web dashboard does not replace the server.

## Web dashboard

**smsgate2** is the Next.js web application. Its interface includes operator views and administrative settings. Availability depends on your account's permissions.

## Server and command-line tools

**syncserver** is the native Rust service; **syncctl** is the accompanying administration CLI. The web bundle is not a standalone server executable.

## Mobile applications

**smsrelay3** is the Android app. The [iOS operator dashboard](ios.md) has a different role and distribution path.
