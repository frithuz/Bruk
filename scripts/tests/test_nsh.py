"""Tests for scripts/nsh.sh, which runs nsh with its workspace's lockfile started from Cargo.lock."""

from __future__ import annotations

import shutil
import stat
import subprocess
import unittest

from support import SCRIPTS_DIR, TempDirTestCase

# Stands in for nsh: prints its arguments, the crate whose dependencies the app lists with their
# licenses, and the lockfile nsh's workspace starts from.
FAKE_NSH = """#!/usr/bin/env bash
echo "args: $*"
echo "licenses of: $BRUK_LICENSES_APP_MANIFEST"
cat .nsh/rust/Cargo.lock
exit 7
"""


class NshTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        # A copy of the script in a repository of its own, since it writes next to itself.
        (self.tmp / "scripts").mkdir()
        shutil.copy2(SCRIPTS_DIR / "nsh.sh", self.tmp / "scripts" / "nsh.sh")
        (self.tmp / "Cargo.lock").write_text("version = 4\n# the app's lock\n", encoding="utf-8")
        self.nsh = self.tmp / "fake-nsh"
        self.nsh.write_text(FAKE_NSH, encoding="utf-8")
        self.nsh.chmod(self.nsh.stat().st_mode | stat.S_IXUSR)

    def run_nsh(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(self.tmp / "scripts" / "nsh.sh"), *args],
            cwd=self.tmp,
            capture_output=True,
            text=True,
            check=False,
            env={"PATH": "/usr/bin:/bin", "NSH_BIN": str(self.nsh)},
        )

    def test_starts_the_workspace_lockfile_from_cargo_lock(self) -> None:
        proc = self.run_nsh("package", "--target", "macos")
        self.assertIn("args: package --target macos", proc.stdout)
        self.assertIn("# the app's lock", proc.stdout)
        self.assertEqual(
            (self.tmp / ".nsh" / "rust" / "Cargo.lock").read_text(encoding="utf-8"),
            (self.tmp / "Cargo.lock").read_text(encoding="utf-8"),
        )

    def test_replaces_a_lockfile_an_earlier_build_left(self) -> None:
        stale = self.tmp / ".nsh" / "rust" / "Cargo.lock"
        stale.parent.mkdir(parents=True)
        stale.write_text("# locked to versions pnpm no longer vendors\n", encoding="utf-8")
        proc = self.run_nsh("run")
        self.assertNotIn("no longer vendors", proc.stdout)
        self.assertIn("# the app's lock", stale.read_text(encoding="utf-8"))

    def test_drops_the_crates_pnpm_vendored_for_an_earlier_lockfile(self) -> None:
        vendored = self.tmp / ".nsh" / "rust" / ".pnpm" / "crates"
        vendored.mkdir(parents=True)
        (vendored / "config.toml").write_text("# the crates of an old lockfile\n", encoding="utf-8")
        generated = self.tmp / ".nsh" / "rust" / "Cargo.toml"
        generated.write_text("[workspace]\n", encoding="utf-8")
        self.run_nsh("package", "--target", "macos")
        self.assertFalse(vendored.parent.exists())
        self.assertTrue(generated.exists())

    def test_lists_the_licenses_of_the_crate_nsh_builds_the_macos_app_through(self) -> None:
        proc = self.run_nsh("package", "--target", "macos")
        manifest = self.tmp / ".nsh" / "rust" / "rust-macos" / "Cargo.toml"
        self.assertIn(f"licenses of: {manifest}", proc.stdout)

    def test_exits_with_nsh_status(self) -> None:
        self.assertEqual(self.run_nsh("package").returncode, 7)


if __name__ == "__main__":
    unittest.main()
