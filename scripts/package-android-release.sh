#!/usr/bin/env bash
# Build, sign and verify every Android release artifact. Preview keys are disposable.
set -euo pipefail
out="$1"
tag="$2"
number="$3"
mode="$4"
[[ "$number" =~ ^[1-9][0-9]{0,8}$ && "$tag" =~ ^[0-9]{2}\.[1-9][0-9]*$ ]]
[[ "$mode" == preview || "$mode" == publish ]]
mkdir -p "$out"
out="$(cd "$out" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf -- "$work"' EXIT
keystore="$work/release.p12"
if [[ "$mode" == preview ]]; then
  export ANDROID_KEYSTORE_PASSWORD="$(openssl rand -hex 24)"
  export ANDROID_KEY_PASSWORD="$ANDROID_KEYSTORE_PASSWORD"
  export ANDROID_KEY_ALIAS=smsrelay-ci-preview
  keytool -genkeypair -storetype PKCS12 -keyalg RSA -keysize 3072 -validity 10 \
    -keystore "$keystore" -alias "$ANDROID_KEY_ALIAS" -dname "CN=SMSGate CI Preview" \
    -storepass:env ANDROID_KEYSTORE_PASSWORD -keypass:env ANDROID_KEY_PASSWORD
else
  : "${ANDROID_KEYSTORE_B64:?Missing protected Android signing keystore}"
  : "${ANDROID_KEYSTORE_PASSWORD:?Missing Android keystore password}"
  : "${ANDROID_KEY_PASSWORD:?Missing Android key password}"
  : "${ANDROID_KEY_ALIAS:?Missing Android key alias}"
  : "${ANDROID_SIGNING_CERT_SHA256:?Missing pinned Android signing certificate fingerprint}"
  (umask 077; printf '%s' "$ANDROID_KEYSTORE_B64" | base64 --decode > "$keystore")
  unset ANDROID_KEYSTORE_B64
fi
expected="$(keytool -J-Duser.language=en -list -v -keystore "$keystore" -alias "$ANDROID_KEY_ALIAS" \
  -storepass:env ANDROID_KEYSTORE_PASSWORD | awk '/SHA256:/{gsub(/:/,"",$2); print tolower($2)}')"
[[ "$expected" =~ ^[0-9a-f]{64}$ ]]
if [[ "$mode" == publish ]]; then
  pinned="$(printf '%s' "$ANDROID_SIGNING_CERT_SHA256" | tr -d ':' | tr '[:upper:]' '[:lower:]')"
  [[ "$expected" == "$pinned" ]] || { echo "Android signing certificate differs from protected release fingerprint"; exit 1; }
fi
sdk="${ANDROID_HOME:?Missing Android SDK}"
signer="$(find "$sdk/build-tools" -type f -name apksigner | sort -V | tail -1)"
[[ -x "$signer" ]]
sign_apk() {
  local src="$1" dst="$2" found
  [[ -s "$src" ]]
  "$signer" sign --ks "$keystore" --ks-key-alias "$ANDROID_KEY_ALIAS" \
    --ks-pass env:ANDROID_KEYSTORE_PASSWORD --key-pass env:ANDROID_KEY_PASSWORD --out "$dst" "$src"
  found="$("$signer" verify --print-certs "$dst" | awk '/certificate SHA-256 digest:/{print tolower($NF)}')"
  [[ "$found" == "$expected" ]]
  rm -f -- "$dst.idsig"
}
cd smsrelay3/android
printf 'release.versionCode=%s\nrelease.versionName=%s\n' "$number" "$tag" > "$work/universal.properties"
cp "$work/universal.properties" "$work/splits.properties"
printf 'splits.abi=armeabi-v7a,arm64-v8a,x86,x86_64\n' >> "$work/splits.properties"
gradle=(bash ./gradlew --no-daemon "-Dorg.gradle.jvmargs=-Xmx2g -XX:MaxMetaspaceSize=768m -Dfile.encoding=UTF-8")
"${gradle[@]}" "-PsmsrelayBuildConfig=$work/universal.properties" :app:assembleRelease :app:bundleRelease
sign_apk app/build/outputs/apk/release/app-release-unsigned.apk "$out/smsrelay3-universal.apk"
jarsigner -keystore "$keystore" -storepass:env ANDROID_KEYSTORE_PASSWORD -keypass:env ANDROID_KEY_PASSWORD \
  -signedjar "$out/smsrelay3.aab" app/build/outputs/bundle/release/app-release.aab "$ANDROID_KEY_ALIAS"
jarsigner -verify "$out/smsrelay3.aab"
bundle_cert="$(keytool -J-Duser.language=en -printcert -jarfile "$out/smsrelay3.aab" \
  | awk '/SHA256:/{gsub(/:/,"",$2); print tolower($2)}')"
[[ "$bundle_cert" == "$expected" ]]
"${gradle[@]}" "-PsmsrelayBuildConfig=$work/splits.properties" :app:assembleRelease
release_dir=app/build/outputs/apk/release
python3 - "$release_dir/output-metadata.json" > "$work/abi-map" <<'PY'
import json, pathlib, sys
wanted = {"armeabi-v7a", "arm64-v8a", "x86", "x86_64"}
metadata = json.loads(pathlib.Path(sys.argv[1]).read_text())
outputs = {}
for item in metadata["elements"]:
    abis = [f["value"] for f in item["filters"] if f["filterType"] == "ABI"]
    name = item["outputFile"]
    if len(abis) != 1 or abis[0] in outputs or pathlib.Path(name).name != name or not name.endswith(".apk"):
        raise SystemExit("unexpected Android release output")
    outputs[abis[0]] = name
if set(outputs) != wanted:
    raise SystemExit(f"ABI APK mismatch: expected {wanted}; found {set(outputs)}")
for abi, name in sorted(outputs.items()):
    print(f"{abi}\t{name}")
PY
while IFS=$'\t' read -r abi file; do
  sign_apk "$release_dir/$file" "$out/smsrelay3-$abi.apk"
done < "$work/abi-map"
for abi in armeabi-v7a arm64-v8a x86 x86_64; do test -s "$out/smsrelay3-$abi.apk"; done
