# Downloads and platforms

Use the [GitHub Releases list](https://github.com/supermarsx/smsgate/releases) as the source of truth for published files. A successful CI job alone does not publish an installer.

## Server

Choose the server archive matching **both** your operating system and CPU: Windows, macOS or Linux; x64 or ARM64. The server archive contains `syncserver` and `syncctl`. A web bundle is a separate artifact.

## Web

Choose the dashboard bundle for a web deployment. It contains web application files; it is not an Android installer.

## Android

An **APK** is an Android application package. An **AAB** is an Android App Bundle for distribution tooling, not a directly installable APK. If architecture-specific packages are offered and you do not know the device architecture, look for a universal APK.

## Apple mobile devices

Check the [iOS preview notes](ios.md) before downloading: an unsigned archive or simulator app is not an installable device IPA.
