# Private registered-device IPA workflow template

Do not install this workflow in public SMSGate. A signed IPA contains the
embedded profile, including registered device identifiers. GitHub artifacts
follow repository read access; environment approval does not restrict
artifact downloads.

After the owner approves or supplies the private
`supermarsx/smsgate-ios-signing` repository, install this template at
`.github/workflows/ios-registered-devices.yml`, with both scripts in
`scripts/`. Protect `main`, require review for all modifications and require
an independent reviewer (prevent self-review) on the `ios-release-testing`
environment, limited to protected branches (the workflow itself permits only `main`).
Private-repository required reviewers need a supported GitHub Enterprise plan;
GitHub Free, Pro and Team do not provide this protection in private repos.
The workflow checks those protections live and stops before signing if absent.
If the feature is not available, use Xcode Release Testing on a controlled Mac
and distribute directly via an approved private channel instead. Limit repository read access to
people who may retrieve signing artifacts. No public release, TestFlight, or
App Store Connect upload is configured. Do not copy the exported IPA to a
public location or change repository visibility while an artifact is retained.

Register the explicit bundle ID `com.supermarsx.smsgate.dashboard` in the
controlling Apple Developer team. Create an Apple Distribution identity and
an App ID-specific **ad hoc** provisioning profile whose device IDs match
the approved testers exactly. Under the protected environment, set
`APPLE_TEAM_ID` as a variable and set the following as environment secrets
directly in GitHub (never paste them in chat):

- `APPLE_DISTRIBUTION_P12_BASE64`: base64 of the password-protected PKCS#12
  containing that Apple Distribution certificate and private key.
- `APPLE_DISTRIBUTION_P12_PASSWORD`: its nonempty export password.
- `APPLE_AD_HOC_PROFILE_BASE64`: base64 of the matching Apple profile.
- `APPLE_APPROVED_UDIDS`: independently verified, whitespace-separated
  list of approved devices. No profile with extra devices may ship.

The reviewer must verify the literal upstream Git commit pin before
approving a manual main-branch dispatch. Verify the app on enrolled hardware
before treating the candidate as usable. Installer output expires after one
day; CI does not transmit it to any tester. Update the reviewed source pin
only by a new reviewed change. The unsigned upstream workflow remains
separate. No signing material is needed for routine builds.

[Apple registered-device distribution](https://developer.apple.com/documentation/xcode/distributing-apps-to-your-development-devices)
· [Ad hoc provisioning profile](https://developer.apple.com/help/account/provisioning-profiles/create-an-ad-hoc-provisioning-profile)
· [Artifact access](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/download-workflow-artifacts)
