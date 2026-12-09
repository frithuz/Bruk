"""Tests for scripts/add-internet-access-policy.sh and the policy it copies into Bruk.app.

crates/factory-app/tests/internet_access_policy.rs checks the policy's hosts against Bruk's own.
"""

from __future__ import annotations

import plistlib
import unittest

from support import REPO_ROOT, TempDirTestCase, has_command, run_script

POLICY = REPO_ROOT / "assets" / "InternetAccessPolicy.plist"


class InternetAccessPolicyFileTests(unittest.TestCase):
    def test_the_policy_is_a_property_list_with_the_keys_little_snitch_reads(self) -> None:
        with POLICY.open("rb") as file:
            policy = plistlib.load(file)
        for key in ("DeveloperName", "Website", "ApplicationDescription"):
            self.assertIsInstance(policy.get(key), str, key)
            self.assertTrue(policy[key].strip(), key)
        connections = policy.get("Connections")
        self.assertIsInstance(connections, list)
        self.assertTrue(connections)
        for entry in connections:
            self.assertIn("Host", entry)
            self.assertTrue(entry.get("Purpose", "").strip(), entry)
            self.assertTrue(
                entry.get("DenyConsequences", "").startswith("If you deny these connections"),
                entry,
            )


class AddInternetAccessPolicyTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.bundle = self.tmp / "out" / "Bruk.app"
        self.copied = self.bundle / "Contents" / "Resources" / "InternetAccessPolicy.plist"

    def add(self, **env: str):
        return run_script(
            "add-internet-access-policy.sh", str(self.bundle), cwd=self.tmp, env=env
        )

    def test_copies_the_policy_into_the_bundles_resources(self) -> None:
        (self.bundle / "Contents" / "Resources").mkdir(parents=True)
        proc = self.add()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.copied.read_bytes(), POLICY.read_bytes())
        self.assertIn("Added the Internet Access Policy", proc.stdout)

    def test_makes_the_resources_folder_when_the_bundle_has_none(self) -> None:
        (self.bundle / "Contents").mkdir(parents=True)
        proc = self.add()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertTrue(self.copied.is_file())

    def test_fails_without_a_bundle(self) -> None:
        proc = self.add()
        self.assertEqual(proc.returncode, 1)
        self.assertIn(f"app bundle not found at {self.bundle}", proc.stderr)
        self.assertFalse(self.bundle.exists())

    def test_fails_without_the_policy(self) -> None:
        (self.bundle / "Contents").mkdir(parents=True)
        missing = self.tmp / "missing.plist"
        proc = self.add(INTERNET_ACCESS_POLICY=str(missing))
        self.assertEqual(proc.returncode, 1)
        self.assertIn(f"no Internet Access Policy at {missing}", proc.stderr)
        self.assertFalse(self.copied.exists())

    @unittest.skipUnless(has_command("plutil"), "plutil is macOS-only")
    def test_fails_on_a_policy_that_isnt_a_property_list(self) -> None:
        (self.bundle / "Contents").mkdir(parents=True)
        broken = self.tmp / "broken.plist"
        broken.write_text("<plist><dict><key>Connections</key></plist>", encoding="utf-8")
        proc = self.add(INTERNET_ACCESS_POLICY=str(broken))
        self.assertNotEqual(proc.returncode, 0)
        self.assertNotIn("Added the Internet Access Policy", proc.stdout)


if __name__ == "__main__":
    unittest.main()
