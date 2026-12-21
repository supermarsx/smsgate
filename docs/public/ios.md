# iOS operator preview

The iPhone and iPad project is an operator dashboard. It is not an SMS inbox or device relay.

## Simulator vs. device

Simulator CI tests with synthetic data. A simulator-only app ZIP cannot be installed on a physical iPhone. A successful unsigned arm64 build checks compilation, not signing, installation or production connectivity.

## Registered-device testing

A device build needs an appropriately signed **IPA** and a provisioning profile covering the registered device. If a release does not provide that build, a simulator ZIP is not a substitute. Never post signing keys, provisioning profiles or device identifiers in an issue.
