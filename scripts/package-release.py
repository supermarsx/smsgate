#!/usr/bin/env python3
"""Build/check the SMSGate release artifacts without publishing anything."""
import argparse
import hashlib
import pathlib
import tarfile
import zipfile

TARGETS = (
    "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
    "x86_64-apple-darwin", "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
)
ABIS = ("armeabi-v7a", "arm64-v8a", "x86", "x86_64")


def bundle(root, filename, entries):
    dest = pathlib.Path(filename)
    if dest.suffix == ".zip":
        with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED) as z:
            for entry in entries:
                p = root / entry
                if p.is_file():
                    z.write(p, entry)
                else:
                    for member in sorted(p.rglob("*")):
                        if member.is_file() and not member.relative_to(root).as_posix().startswith(".next/cache/"):
                            z.write(member, member.relative_to(root).as_posix())
    else:
        with tarfile.open(dest, "w:gz") as t:
            for entry in entries:
                t.add(root / entry, arcname=entry, filter=lambda info: None if info.name == ".next/cache" or info.name.startswith(".next/cache/") else info)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("component", choices=("server", "web", "verify"))
    parser.add_argument("value", help="Rust target or artifact directory for verify")
    args = parser.parse_args()
    if args.component == "verify":
        root = pathlib.Path(args.value)
        expected = set()
        for target in TARGETS:
            ext = "zip" if "windows" in target else "tar.gz"
            expected.update(f"{p}-{target}.{ext}" for p in ("syncserver", "smsgate2"))
        expected.update(f"smsrelay3-{a}.apk" for a in ("universal", *ABIS))
        expected.add("smsrelay3.aab")
        seen = {p.name for p in root.iterdir() if p.is_file() and p.stat().st_size}
        if seen != expected:
            raise SystemExit(f"asset inventory mismatch: missing={sorted(expected-seen)} unexpected={sorted(seen-expected)}")
        for target in TARGETS:
            ext = "zip" if "windows" in target else "tar.gz"
            s = ".exe" if ext == "zip" else ""
            for prefix, required in [
                ("syncserver", {"syncserver" + s, "syncctl" + s}),
                ("smsgate2", {"package.json", "package-lock.json", "next.config.js", ".next/BUILD_ID"}),
            ]:
                p = root / f"{prefix}-{target}.{ext}"
                if ext == "zip":
                    with zipfile.ZipFile(p) as z:
                        names = set(z.namelist())
                else:
                    with tarfile.open(p) as t:
                        names = set(t.getnames())
                if not required <= names:
                    raise SystemExit(f"incomplete {p.name}: {sorted(required-names)}")
        for name in sorted(p for p in expected if p.endswith((".apk", ".aab"))):
            with zipfile.ZipFile(root / name) as z:
                if z.testzip() is not None:
                    raise SystemExit(f"corrupt Android archive: {name}")
                required = "AndroidManifest.xml" if name.endswith(".apk") else "BundleConfig.pb"
                if required not in z.namelist():
                    raise SystemExit(f"missing {required} in {name}")
        lines = []
        for name in sorted(expected):
            with (root / name).open("rb") as stream:
                lines.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {name}\n")
        (root / "SHA256SUMS").write_text("".join(lines), encoding="utf-8")
        print(f"Verified {len(expected)} release assets and wrote SHA256SUMS")
        return
    target = args.value
    if target not in TARGETS:
        raise SystemExit(f"unknown target: {target}")
    ext = "zip" if "windows" in target else "tar.gz"
    if args.component == "server":
        suffix = ".exe" if ext == "zip" else ""
        root = pathlib.Path("syncserver/target") / target / "release"
        entries = [p + suffix for p in ("syncserver", "syncctl")]
        prefix = "syncserver"
    else:
        root = pathlib.Path("smsgate2")
        entries = [".next", "package.json", "package-lock.json", "next.config.js", "config/app.config.json", "config/app.config.dev.json"]
        entries.extend(p for p in ("public", "locales") if (root / p).is_dir())
        prefix = "smsgate2"
    for entry in entries:
        if not (root / entry).exists():
            raise SystemExit(f"missing build output: {root / entry}")
    bundle(root, f"{prefix}-{target}.{ext}", entries)


if __name__ == "__main__":
    main()
