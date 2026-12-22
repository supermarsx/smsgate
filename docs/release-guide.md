# SMSGate releases and packaging

Use [GitHub Releases](https://github.com/supermarsx/smsgate/releases) for published assets and [Actions](https://github.com/supermarsx/smsgate/actions) for build evidence. An Actions artifact, an unsigned APK and an installable release are three different things.

[System architecture](architecture.md) · [Android permissions](smsrelay3-permissions.md) · [Server operations](runbooks-syncserver.md)

## What is available vs. what the release work targets

**Published baseline:** [release 26.12](https://github.com/supermarsx/smsgate/releases/tag/26.12) lists six `syncserver` archives, six `smsgate2` bundles and `app-release-unsigned.apk`. An unsigned APK is not a deployable app. The baseline workflow packs only the server executable into each server archive. It does not publish an iOS app, a desktop relay, a signed Android delivery set, or a checksum manifest.

**Target release contract:** the package set below describes the automated release work, not an assertion that the next release has shipped. Use the actual asset list and exact workflow run to verify any given tag.

| Artifact | Target set | Distribution and verification |
| --- | --- | --- |
| Rust server and admin CLI | Linux GNU, macOS and Windows, each x64 and ARM64. Each archive should contain both `syncserver` and `syncctl` (with `.exe` on Windows). | Native binaries inside `.tar.gz` (Unix) or `.zip` (Windows); match the target architecture. Verify both tools are present. |
| Dashboard | Web bundles for the same six declared target labels. | Next.js bundle, **not** a native executable. Check its runtime instructions and startup before deployment. |
| Android APKs | One signed universal APK plus separate signed APKs for ARMv7, ARM64, x86 and x86_64. | Use **either** the universal APK or the matching ABI APK on a compatible managed device. Verify the app-signing certificate before installation. |
| Android App Bundle | One signed `.aab`. | Distribution input, not an APK or a direct sideload. Do not equate an Actions-built bundle with a listing or approval in any app store. |
| Integrity | `SHA256SUMS` covering the exact release files. | Require each expected artifact before publishing. Verify the file's checksum before deployment; checksum verification does not substitute for verifying the Android signing certificate. |
| iOS / iPadOS dashboard | Separate native operator preview, verified in CI. | Simulator app and unsigned ARM64 device archive only; not a signed `.ipa`, store release, or SMS relay. See [iOS and desktop relay](#ios-and-desktop-relay). |
| Desktop relay | No native desktop SMS relay in the release set. | Desktop server archives and the browser dashboard do not capture device SMS. |

### Build and publication flow

```mermaid
flowchart TB
    Source["Eligible source revision"] --> Host["Build server and syncctl<br/>3 operating systems × 2 architectures"]
    Source --> Web["Build dashboard bundles"]
    Source --> Android["Build Android APKs and AAB"]
    Android --> Signature["Verify signing identity"]
    Host --> Inventory{"Complete expected artifact set?"}
    Web --> Inventory
    Signature --> Inventory
    Inventory -->|No| Stop["Stop · do not publish"]
    Inventory -->|Yes| Hash["Write and verify SHA256SUMS"]
    Hash --> Publish["Publish one GitHub release"]
    Source -.-> Preview["Nonpublishing check<br/>disposable signing key and CI artifacts only"]
```

The release workflow stays off until the repository variable `SMSGATE_SIGNED_RELEASES_ENABLED` is set to `true`. First configure the `smsgate-android-release` environment and its Android signer. Then trigger **Release Stack** on the default branch. A push does not start Release Stack. The workflow uses `scripts/package-release.py` to check the package inventory before publication and generate `SHA256SUMS`. The preview path is nonpublishing, and successful packaging does not establish a public release or a live deployment.

A preview checks buildability and package shape. Its disposable signing key is not an update-compatible signing identity. No publish job should run from a preview branch. If a target is missing, investigate that job rather than installing from a partial set.

## Verify and use a release

1. Open the **specific tag** on the project's Releases page. Match the platform and architecture, and confirm the required companion files exist. The available asset list is authoritative; the matrix table above is a target.
2. Where `SHA256SUMS` is published, download it alongside the relevant file. Compare the downloaded digest to **that filename's** entry. If you have the full set in one directory, check it from that directory.
3. For APKs, confirm the verified signer SHA-256 digest matches the expected certificate fingerprint provided by your administrator. Only install a build signed with the approved key. Existing installations must keep their signing identity to receive normal in-place updates.
4. For a server bundle, extract and check both program names. Run `syncctl --help` to verify the CLI runs on the target. For a real upgrade, use the [operations runbook](runbooks-syncserver.md), back up your data, and verify readiness and the actual backend with synthetic traffic before cutover.

```sh
# Linux, full set from a tag that contains SHA256SUMS.
sha256sum --check SHA256SUMS

# macOS, full set.
shasum -a 256 -c SHA256SUMS

# Android SDK Build Tools: verify one APK and print its signer fingerprint.
apksigner verify --print-certs /path/to/smsrelay3.apk
```

On Windows, run `Get-FileHash -Algorithm SHA256 .\downloaded-file.zip` in PowerShell, and compare the reported hash to the matching manifest entry. Do not substitute an unsigned or debug build when a required signed asset is unavailable.

## Build from a checkout for verification

Use the repository's existing lockfiles and the toolchain selected by the checked-out workflow. The staged Android dependency set compiles against API 37 with min SDK 29 (Android 10); compile SDK, minimum SDK and signing policy are independent.

```sh
# Host-native server and CLI. Append --target <rust-target> only with the
# correct linker and target tooling installed.
(cd syncserver && cargo build --locked --release --bin syncserver --bin syncctl)

# Dashboard compilation (not a native executable).
(cd smsgate2 && bun install --frozen-lockfile && bun run build)

# Android debug package and tests; not a release-signed APK.
(cd smsrelay3/android && ./gradlew :app:testDebugUnitTest :app:assembleDebug)
```

For an authorized release build, [the Gradle configuration](../smsrelay3/android/app/build.gradle) supports release signing and ABI selection through build-time properties. Never commit keystores, passwords or generated signing files. The publishing path requires `ANDROID_KEYSTORE_B64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_PASSWORD`, `ANDROID_KEY_ALIAS`, and the approved `ANDROID_SIGNING_CERT_SHA256`. Configure these in the authorized GitHub Actions release environment; do not put their values in logs or source control. The verified signer must match the configured certificate fingerprint. Passing `assembleRelease` alone does not prove the output is signed. AGP 9 does not generate legacy density-split APKs; use the app bundle distribution path for density splits.

## iOS and desktop relay

The historical [iPhone and iPad preview run](https://github.com/supermarsx/smsgate/actions/runs/50375121287) verified the native dashboard’s API tests, install and launch on an iPhone simulator, and a simulator app artifact. Those older artifacts predate the summary-only privacy fix. For a current simulator ZIP, use the [standalone iOS dashboard verification](https://github.com/supermarsx/smsgate/actions/workflows/ios-dashboard-preview.yml) run for the commit you intend to test. The app signs in with a human account (with a TOTP step when required), reads and claims events over HTTPS, and does not request SMS permissions. The [ARM64 device archive job](https://github.com/supermarsx/smsgate/actions/runs/50376750757/job/155417636742) verified that an unsigned generic iOS device archive builds. It is not installable on a normal device as delivered. A signed IPA and public distribution have not been verified or published; production signing, provisioning and a private [Ad Hoc signing workflow for registered devices](../ios-dashboard/private-signing/readme.md) remain separate steps. No device IPA is uploaded by this public repository.

There is no iOS or desktop SMS relay in that preview. Apple's [Message Filter extension](https://developer.apple.com/documentation/identitylookup/sms-and-mms-message-filtering) is for classifying messages from unknown senders, not general inbox access. [TelephonyMessagingKit](https://developer.apple.com/documentation/telephonymessagingkit) has its own restrictions: it requires an eligible iPhone in the EU, the applicable entitlement and selection as the default carrier messaging app. It is not part of this dashboard or a portable Android-relay replacement.

For Android distribution, consult the official [app-signing guide](https://developer.android.com/studio/publish/app-signing) and the project's [SMS permission notes](smsrelay3-permissions.md) before choosing an MDM or store channel.
