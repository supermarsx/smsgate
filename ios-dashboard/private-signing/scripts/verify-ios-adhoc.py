import datetime
import hashlib
import pathlib
import plistlib
import re
import sys
import zipfile

BUNDLE = "com.supermarsx.smsgate.dashboard"


def reject():
    raise ValueError("Invalid signing input or exported app")


def profile_status(profile, team, devices, now):
    ent = profile["Entitlements"]
    expiry = profile["ExpirationDate"].replace(tzinfo=datetime.timezone.utc)
    approved = {x.lower() for x in devices.split()}
    actual = {x.lower() for x in profile.get("ProvisionedDevices", [])}
    if (not re.fullmatch(r"[A-Z0-9]{10}", team)
        or profile.get("TeamIdentifier") != [team]
        or profile.get("ApplicationIdentifierPrefix") != [team]
        or "iOS" not in profile.get("Platform", [])
        or expiry <= now or profile.get("ProvisionsAllDevices", False)
        or ent.get("get-task-allow") is not False
        or ent.get("application-identifier") != f"{team}.{BUNDLE}"
        or ent.get("com.apple.developer.team-identifier") != team
        or not approved or approved != actual
        or any(not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{8}-[0-9a-f]{16}", x) for x in approved)
        or not re.fullmatch(r"[0-9a-fA-F-]{36}", profile.get("UUID", ""))):
        reject()
    return profile["UUID"]


def main():
    mode, *args = sys.argv[1:]
    if mode == "profile":
        profile_path, identities_path, team = args
        import os
        profile = plistlib.loads(pathlib.Path(profile_path).read_bytes())
        uuid = profile_status(profile, team, os.environ["APPROVED_DEVICES"], datetime.datetime.now(datetime.timezone.utc))
        hashes = {hashlib.sha1(x).hexdigest().upper() for x in profile["DeveloperCertificates"]}
        ids = re.findall(r'(?m)^\s*\d+\) ([A-F0-9]{40}) "Apple Distribution:[^"\n]+"\s*$', pathlib.Path(identities_path).read_text())
        if len(ids) != 1 or ids[0] not in hashes:
            reject()
        print(uuid, ids[0])
    elif mode == "options":
        path, team, uuid, fingerprint = args
        pathlib.Path(path).write_bytes(plistlib.dumps({
            "method": "release-testing", "destination": "export",
            "signingStyle": "manual", "signingCertificate": fingerprint,
            "teamID": team, "provisioningProfiles": {BUNDLE: uuid},
            "manageAppVersionAndBuildNumber": False, "thinning": "<none>",
        }))
    elif mode == "extract":
        (path,) = args
        with zipfile.ZipFile(path) as ipa:
            root = "Payload/SMSGateDashboard.app/"
            entries = ipa.infolist()
            if len(entries) > 1024 or len({x.filename for x in entries}) != len(entries):
                reject()
            if sum(x.file_size for x in entries) > 128 * 1024 * 1024:
                reject()
            for item in entries:
                name = item.filename
                p = pathlib.PurePosixPath(name)
                mode_bits = item.external_attr >> 16
                if p.is_absolute() or ".." in p.parts or "\\" in name or (mode_bits & 0xF000) == 0xA000:
                    reject()
                if not item.is_dir() and not name.startswith(root):
                    reject()
    elif mode == "verify":
        info_path, signed_path, profile_path, team = args
        info = plistlib.loads(pathlib.Path(info_path).read_bytes())
        signed = plistlib.loads(pathlib.Path(signed_path).read_bytes())
        profile = plistlib.loads(pathlib.Path(profile_path).read_bytes())["Entitlements"]
        if (info["CFBundleIdentifier"] != BUNDLE
            or info["CFBundleSupportedPlatforms"] != ["iPhoneOS"]
            or signed.get("application-identifier") != f"{team}.{BUNDLE}"
            or signed.get("com.apple.developer.team-identifier") != team
            or signed.get("get-task-allow", False)
            or any(key not in {"application-identifier", "com.apple.developer.team-identifier", "get-task-allow", "keychain-access-groups"} for key in signed)):
            reject()
        groups = signed.get("keychain-access-groups", [])
        allowed_groups = profile.get("keychain-access-groups", [])
        if any(group != f"{team}.{BUNDLE}" for group in groups) or (
            groups and not ({f"{team}.{BUNDLE}", f"{team}.*"} & set(allowed_groups))
        ):
            reject()
    else:
        reject()


if __name__ == "__main__":
    try:
        main()
    except Exception:
        sys.exit("Signing preflight or export validation rejected the input (details withheld).")
