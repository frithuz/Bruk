"""Tests for scripts/nsh-cli.sh, which runs the nsh CLI pnpm installs, at the nsh-core version in Cargo.lock."""

from __future__ import annotations

import shutil
import stat
import subprocess
import unittest
from pathlib import Path

from support import REPO_ROOT, SCRIPTS_DIR, TempDirTestCase

CARGO_LOCK = """version = 4

[[package]]
name = "nsh-cli"
version = "9.9.9"

[[package]]
name = "nsh-core"
version = "0.6.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""

# Laid out as pnpm writes package.json, with a script whose name holds "nsh" and another tool.
PACKAGE_JSON = """{{
  "private": true,
  "scripts": {{
    "dev:nsh": "bash scripts/nsh-cli.sh run --target macos"
  }},
  "devDependencies": {{
    "jq": "gh-release:jqlang/jq@jq-1.8.2",
    "nsh": "gh-release:longbridge/nsh@{version}"
  }}
}}
"""

# Stands in for nsh: prints its version, or its arguments and the lockfile nsh's workspace starts from.
FAKE_NSH = """#!/usr/bin/env bash
if [ "$1" = --version ]; then
  echo "{version_line}"
  exit 0
fi
echo "args: $*"
cat .nsh/rust-describe/Cargo.lock
"""


def make_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class NshCliTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        # Copies of the scripts in a repository of their own, since nsh.sh writes next to itself.
        (self.tmp / "scripts").mkdir()
        for name in ("build-channel", "channels.json", "nsh.json"):
            shutil.copy2(REPO_ROOT / name, self.tmp / name)
        for script in ("nsh-cli.sh", "nsh.sh", "channel.py"):
            shutil.copy2(SCRIPTS_DIR / script, self.tmp / "scripts" / script)
        (self.tmp / "Cargo.lock").write_text(CARGO_LOCK, encoding="utf-8")
        self.pin_nsh("0.6.1")

    def pin_nsh(self, version: str) -> None:
        (self.tmp / "package.json").write_text(
            PACKAGE_JSON.format(version=version), encoding="utf-8"
        )

    def install_nsh(self, version_line: str) -> None:
        make_executable(
            self.tmp / "node_modules" / ".bin" / "nsh", FAKE_NSH.format(version_line=version_line)
        )

    def run_nsh_cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        # An nsh on PATH is not the one the script runs.
        make_executable(self.tmp / "fake-bin" / "nsh", FAKE_NSH.format(version_line="nsh 0.6.1"))
        return subprocess.run(
            ["bash", str(self.tmp / "scripts" / "nsh-cli.sh"), *args],
            cwd=self.tmp,
            capture_output=True,
            text=True,
            check=False,
            env={"PATH": f"{self.tmp / 'fake-bin'}:/usr/bin:/bin"},
        )

    def test_runs_pnpms_nsh_through_nsh_sh_when_it_is_the_locked_version(self) -> None:
        self.install_nsh("nsh 0.6.1 (abc1234)")
        proc = self.run_nsh_cli("package", "--target", "macos")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("args: package --target macos", proc.stdout)
        self.assertEqual(
            (self.tmp / ".nsh" / "rust-describe" / "Cargo.lock").read_text(encoding="utf-8"),
            CARGO_LOCK,
        )

    def test_refuses_when_package_json_and_cargo_lock_disagree(self) -> None:
        self.pin_nsh("0.6.2")
        self.install_nsh("nsh 0.6.1 (abc1234)")
        proc = self.run_nsh_cli("package")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(
            "package.json installs nsh 0.6.2, but Cargo.lock locks nsh-core 0.6.1", proc.stderr
        )
        self.assertIn("Move both to the same version", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_refuses_an_installed_nsh_of_another_version(self) -> None:
        self.install_nsh("nsh 0.6.10 (abc1234)")
        proc = self.run_nsh_cli("package")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("is nsh 0.6.10 (abc1234), not nsh 0.6.1", proc.stderr)
        self.assertIn("pnpm install", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_refuses_when_nsh_is_not_installed(self) -> None:
        proc = self.run_nsh_cli("run")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("nsh CLI not found", proc.stderr)
        self.assertIn("node_modules/.bin/nsh", proc.stderr)
        self.assertIn("pnpm install", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_check_passes_when_the_versions_agree_without_running_nsh(self) -> None:
        proc = self.run_nsh_cli("--check")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout, "")
        self.assertFalse((self.tmp / ".nsh").exists())

    def test_run_will_not_start_a_mismatched_dev_host(self) -> None:
        self.install_nsh("nsh 0.6.1")
        (self.tmp / "build-channel").write_text("release")
        proc = self.run_nsh_cli("run")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("expected dev", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_check_fails_when_the_versions_disagree(self) -> None:
        self.pin_nsh("0.7.0")
        proc = self.run_nsh_cli("--check")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(
            "package.json installs nsh 0.7.0, but Cargo.lock locks nsh-core 0.6.1", proc.stderr
        )

    def test_fails_when_package_json_installs_no_nsh(self) -> None:
        (self.tmp / "package.json").write_text(
            '{\n  "devDependencies": {\n    "jq": "gh-release:jqlang/jq@jq-1.8.2"\n  }\n}\n',
            encoding="utf-8",
        )
        self.install_nsh("nsh 0.6.1 (abc1234)")
        proc = self.run_nsh_cli("package")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("package.json has no", proc.stderr)
        self.assertIn("nsh 0.6.1", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_check_refuses_a_second_nsh_core_even_when_the_first_matches(self) -> None:
        (self.tmp / "Cargo.lock").write_text(
            CARGO_LOCK + '\n[[package]]\nname = "nsh-core"\nversion = "0.7.0"\n', encoding="utf-8"
        )
        proc = self.run_nsh_cli("--check")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("multiple copies of nsh-core", proc.stderr)

    def test_fails_when_cargo_lock_locks_no_nsh_core(self) -> None:
        (self.tmp / "Cargo.lock").write_text(
            'version = 4\n\n[[package]]\nname = "nsh-cli"\nversion = "9.9.9"\n', encoding="utf-8"
        )
        self.install_nsh("nsh 9.9.9 (abc1234)")
        proc = self.run_nsh_cli("package")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("locks no nsh-core", proc.stderr)


if __name__ == "__main__":
    unittest.main()
