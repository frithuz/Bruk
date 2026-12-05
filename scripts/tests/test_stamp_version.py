"""Tests for scripts/stamp-version.sh, which writes a release's version into the build."""

from __future__ import annotations

import json
import shutil
import unittest

from support import REPO_ROOT, TempDirTestCase, has_command, run_script

DESKTOP_MANIFEST = "crates/factory-desktop/Cargo.toml"


@unittest.skipUnless(
    has_command("jq"), "stamp-version.sh needs jq: run `pnpm install`, then `pnpm exec task test:scripts`"
)
class StampVersionTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        # This repository's own files, so a change to them that the script can't stamp shows.
        (self.tmp / "crates" / "factory-desktop").mkdir(parents=True)
        shutil.copy2(REPO_ROOT / DESKTOP_MANIFEST, self.tmp / DESKTOP_MANIFEST)
        shutil.copy2(REPO_ROOT / "nsh.json", self.tmp / "nsh.json")
        # No Cargo.lock, so the script doesn't run cargo.

    def stamp(self, version: str):
        return run_script("stamp-version.sh", version, cwd=self.tmp)

    def manifest(self) -> str:
        return (self.tmp / DESKTOP_MANIFEST).read_text(encoding="utf-8")

    def nsh(self) -> dict:
        return json.loads((self.tmp / "nsh.json").read_text(encoding="utf-8"))

    def test_stamps_the_desktop_package_and_nsh_json(self) -> None:
        original_manifest = self.manifest()
        original_nsh = self.nsh()

        proc = self.stamp("v1.4.2")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("Stamped release version 1.4.2", proc.stdout)

        expected_manifest = original_manifest.replace('version = "0.0.0"', 'version = "1.4.2"', 1)
        self.assertNotEqual(expected_manifest, original_manifest, "no version line to stamp")
        self.assertEqual(self.manifest(), expected_manifest)
        self.assertEqual(self.nsh(), {**original_nsh, "version": "1.4.2"})

    def test_accepts_prerelease_and_build_metadata(self) -> None:
        proc = self.stamp("2.0.0-rc.1+build.7")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.nsh()["version"], "2.0.0-rc.1+build.7")
        self.assertIn('version = "2.0.0-rc.1+build.7"', self.manifest())

    def test_only_the_package_version_changes(self) -> None:
        manifest = self.tmp / DESKTOP_MANIFEST
        manifest.write_text(
            '[package]\nname = "factory-desktop"\nversion = "0.0.0"\n\n'
            '[dependencies]\nversion = "9.9.9"\n',
            encoding="utf-8",
        )
        proc = self.stamp("1.0.0")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            self.manifest(),
            '[package]\nname = "factory-desktop"\nversion = "1.0.0"\n\n'
            '[dependencies]\nversion = "9.9.9"\n',
        )

    def test_refuses_a_version_that_is_not_semver(self) -> None:
        before = (self.manifest(), self.nsh())
        for version in ("1.2", "v1.2.3.4", "latest", "1.2.3-"):
            with self.subTest(version=version):
                proc = self.stamp(version)
                self.assertEqual(proc.returncode, 1)
                self.assertIn("invalid SemVer version", proc.stderr)
        self.assertEqual((self.manifest(), self.nsh()), before)

    def test_fails_when_the_manifest_has_no_package_version(self) -> None:
        # A version line in a later table is not the package's.
        (self.tmp / DESKTOP_MANIFEST).write_text(
            '[package]\nname = "factory-desktop"\nversion.workspace = true\n\n'
            '[dependencies]\nversion = "9.9.9"\n',
            encoding="utf-8",
        )
        proc = self.stamp("1.0.0")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("failed to locate [package] version", proc.stderr)

    def test_needs_exactly_one_argument(self) -> None:
        proc = run_script("stamp-version.sh", cwd=self.tmp)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("usage:", proc.stderr)


if __name__ == "__main__":
    unittest.main()
