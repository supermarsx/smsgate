# SMSGate for iPhone and iPad: release readiness

The native dashboard is an operator client, not the Android SMS relay. The
iPhone simulator preview tests local sign-in and event operations against
synthetic fixtures; it does not prove a production login or iPad runtime.
Use only a trusted HTTPS server running the hardened bearer and event
authorization code and the event-summary endpoint. The app receives only event ID, state, and receipt time. Older servers are not supported: the client never falls back to the full event feed.

## What CI checks

The iOS build verification workflow can be called without signing credentials.
It uploads a simulator-only app ZIP as an Actions artifact and checks that
the Release scheme archives for generic iOS as an unsigned arm64 build. The
archive is not an installable IPA and is not published. The simulator artifact
is not an iPhone download.

## Before enabling signed distribution

1. Choose a distribution route. TestFlight requires an App Store Connect app
   record, appropriate distribution signing and an approved upload path.
   Registered-device testing instead requires an eligible provisioning profile
   populated with the registered device identifiers. These are separate routes,
   not interchangeable exports.
2. Use the owner-controlled Apple Developer team and register an explicit
   bundle ID. The project currently uses `com.supermarsx.smsgate.dashboard`;
   confirm it is available to the team or change it consistently in the build,
   simulator launch and app identifier checks.
3. Match the signing certificate and private key, provisioning profile,
   intended export method, team ID, bundle ID and enabled app entitlements.
   Set version/build numbers in Xcode and validate device-only Keychain behavior,
   trusted-server login/TOTP, session revocation and iPad layout on real hardware.
4. Only then add a separately approved signing job, restricted to a protected
   branch or release tag and an isolated, approval-protected environment.
   Store credentials there rather than in source, shell output or artifacts:
   examples are a distribution certificate and password where needed, and a
   least-privilege App Store Connect API key only for the chosen upload route.
   Do not grant the unsigned reusable workflow access to those secrets. Do not
   expose signed artifacts from pull requests or publish an IPA by default.

See Apple's [registered-device distribution guide](https://developer.apple.com/documentation/xcode/distributing-apps-to-your-development-devices)
and [TestFlight overview](https://developer.apple.com/testflight/). Apple's
[TelephonyMessagingKit](https://developer.apple.com/documentation/telephonymessagingkit)
default-carrier-app eligibility does not make this operator dashboard an SMS
relay.
