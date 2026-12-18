#!/usr/bin/env bash
set +x
set -euo pipefail
umask 077
source_dir="$1"
output="$2"
validator="$(dirname "$0")/verify-ios-adhoc.py"
bundle=com.supermarsx.smsgate.dashboard
test -n "${TEAM_ID:-}" && test -n "${CERT_P12:-}" && test -n "${CERT_PASSWORD:-}" &&
  test -n "${PROFILE:-}" && test -n "${APPROVED_DEVICES:-}" ||
  { echo "Required private signing input is missing" >&2; exit 1; }
scratch="$(mktemp -d)"
key="$scratch/build.keychain-db"
installed=""
cleanup() {
  set +e
  security delete-keychain "$key" >/dev/null 2>&1
  if [[ -n "$installed" ]]; then rm -f -- "$installed"; fi
  rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
fail() { echo "$1" >&2; exit 1; }
(
  printf '%s' "$CERT_P12" | base64 -D > "$scratch/identity.p12"
  printf '%s' "$PROFILE" | base64 -D > "$scratch/profile.mobileprovision"
) 2>/dev/null || fail "Could not decode signing inputs"
unset CERT_P12 PROFILE
pw="$(openssl rand -hex 32)"
(
  security create-keychain -p "$pw" "$key"
  security unlock-keychain -p "$pw" "$key"
  security set-keychain-settings -lut 1800 "$key"
  security import "$scratch/identity.p12" -k "$key" -P "$CERT_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pw" "$key"
  security find-identity -v -p codesigning "$key" > "$scratch/identities"
  security cms -D -i "$scratch/profile.mobileprovision" > "$scratch/profile.plist"
) > "$scratch/preflight.log" 2>&1 || fail "Could not prepare Apple signing material"
unset CERT_PASSWORD pw
read -r uuid identity < <(python3 "$validator" profile "$scratch/profile.plist" "$scratch/identities" "$TEAM_ID")
unset APPROVED_DEVICES
test -n "$uuid" && test -n "$identity" || fail "Signing material does not match the authorized profile"
# Modern Xcode uses a user-local cache. Refuse to overwrite any existing profile.
dir="$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles"
mkdir -p "$dir"
test ! -e "$dir/$uuid.mobileprovision" || fail "An existing provisioning profile uses this UUID"
cp "$scratch/profile.mobileprovision" "$dir/$uuid.mobileprovision"
installed="$dir/$uuid.mobileprovision"
xcodebuild -help > "$scratch/xcode-help" 2>&1 || fail "Could not inspect Xcode export methods"
grep -q 'release-testing' "$scratch/xcode-help" || fail "Xcode lacks current Release Testing export"
python3 "$validator" options "$scratch/ExportOptions.plist" "$TEAM_ID" "$uuid" "$identity"
# Export also searches the user-domain keychain list. macos-26 is a fresh hosted runner.
security list-keychains -d user -s "$key" > "$scratch/keychains.log" 2>&1 || fail "Could not select temporary keychain"
project="$source_dir/SMSGateDashboard.xcodeproj"
xcodebuild -project "$project" -scheme SMSGateDashboard -configuration Release \
  -destination 'generic/platform=iOS' -archivePath "$scratch/Dashboard.xcarchive" \
  CODE_SIGN_STYLE=Manual DEVELOPMENT_TEAM="$TEAM_ID" CODE_SIGN_IDENTITY="$identity" \
  PROVISIONING_PROFILE_SPECIFIER="$uuid" PRODUCT_BUNDLE_IDENTIFIER="$bundle" \
  "OTHER_CODE_SIGN_FLAGS=--keychain $key" archive > "$scratch/archive.log" 2>&1 ||
  fail "Xcode could not sign the device archive; check the team, identity, profile and project settings"
xcodebuild -exportArchive -archivePath "$scratch/Dashboard.xcarchive" \
  -exportPath "$scratch/export" -exportOptionsPlist "$scratch/ExportOptions.plist" \
  > "$scratch/export.log" 2>&1 || fail "Xcode could not export a Release Testing IPA"
shopt -s nullglob
ipas=("$scratch/export/"*.ipa)
[[ "${#ipas[@]}" == 1 ]] || fail "Expected one signed IPA"
python3 "$validator" extract "${ipas[0]}"
ditto -x -k "${ipas[0]}" "$scratch/extracted" > "$scratch/expand.log" 2>&1 || fail "Could not expand the IPA"
app="$scratch/extracted/Payload/SMSGateDashboard.app"
(
  codesign --verify --deep --strict "$app"
  codesign -d --entitlements "$scratch/signed.plist" "$app"
  codesign -d --extract-certificates "$scratch/signer-" "$app"
  test "$(openssl dgst -sha1 "$scratch/signer-0" | awk '{print toupper($NF)}')" = "$identity"
  cmp -s "$app/embedded.mobileprovision" "$scratch/profile.mobileprovision"
  xcrun lipo -archs "$app/SMSGateDashboard" | grep -qw arm64
) > "$scratch/verify.log" 2>&1 || fail "Export signature or embedded profile verification failed"
python3 "$validator" verify "$app/Info.plist" "$scratch/signed.plist" "$scratch/profile.plist" "$TEAM_ID"
mkdir -p "$output"
cp "${ipas[0]}" "$output/SMSGateDashboard.ipa"
