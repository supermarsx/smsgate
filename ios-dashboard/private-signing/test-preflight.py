import datetime
import importlib.util
import pathlib
import unittest

ROOT = pathlib.Path(__file__).parent
SPEC = importlib.util.spec_from_file_location("verify", ROOT / "scripts" / "verify-ios-adhoc.py")
verify = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verify)
NOW = datetime.datetime.now(datetime.timezone.utc)
TEAM = "AB123C456D"
UDID = "a" * 40


def profile():
    return {
        "Entitlements": {"get-task-allow": False, "application-identifier": TEAM + "." + verify.BUNDLE,
                         "com.apple.developer.team-identifier": TEAM},
        "ExpirationDate": NOW + datetime.timedelta(days=1), "TeamIdentifier": [TEAM],
        "ApplicationIdentifierPrefix": [TEAM], "Platform": ["iOS"],
        "ProvisionedDevices": [UDID], "UUID": "01234567-89AB-CDEF-0123-456789ABCDEF",
    }


class PreflightTests(unittest.TestCase):
    def test_exact_profile_and_device_set(self):
        self.assertEqual(verify.profile_status(profile(), TEAM, UDID.upper(), NOW), profile()["UUID"])

    def test_invalid_profiles(self):
        for changes in ({"ExpirationDate": NOW}, {"TeamIdentifier": ["ZZ12345678"]},
                        {"ApplicationIdentifierPrefix": ["ZZ12345678"]}, {"ProvisionedDevices": []},
                        {"ProvisionedDevices": [UDID, "b" * 40]}, {"ProvisionsAllDevices": True}):
            candidate = {**profile(), **changes}
            with self.subTest(changed_fields=list(changes)), self.assertRaises(ValueError):
                verify.profile_status(candidate, TEAM, UDID, NOW)

    def test_wrong_bundle_and_debug_profile(self):
        for field, value in (("get-task-allow", True), ("application-identifier", TEAM + ".wrong")):
            candidate = profile()
            candidate["Entitlements"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify.profile_status(candidate, TEAM, UDID, NOW)

    def test_workflow_private_guard_at_job_and_upload(self):
        config = (ROOT / "workflow.yml").read_text()
        guards = [line for line in config.splitlines() if "if:" in line and "private ==" in line]
        self.assertEqual(len(guards), 2)
        for guard in guards:
            self.assertIn("github.event.repository.private == true", guard)
            self.assertIn("supermarsx/smsgate-ios-signing", guard)
            self.assertIn("refs/heads/main", guard)
        for trigger in ("pull_request:", "workflow_call:", "push:", "contents: write"):
            self.assertNotIn(trigger, config)


if __name__ == "__main__":
    unittest.main()
