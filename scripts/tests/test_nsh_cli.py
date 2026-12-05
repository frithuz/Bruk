"""Tests for scripts/nsh-cli.sh, which installs and runs the nsh CLI at the nsh-core version in Cargo.lock."""

from __future__ import annotations

import shutil
import stat
import subprocess
import unittest
from pathlib import Path

from support import SCRIPTS_DIR, TempDirTestCase

CARGO_LOCK = """version = 4

[[package]]
name = "nsh-cli"
version = "9.9.9"

[[package]]
name = "nsh-core"
version = "0.6.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""

# Stands in for pnpm: names a global bin directory, warning on stderr as pnpm does, and for
# `add -g crate:nsh-cli@<version>` logs what it was asked and installs an nsh of that version.
FAKE_PNPM = """#!/usr/bin/env bash
case "$1 $2" in
  "bin -g")
    echo "[WARN] Using --global skips the package manager check for this project" >&2
    echo "$GLOBAL_BIN"
    ;;
  "add -g")
    echo "add $3 strip=${CARGO_PROFILE_RELEASE_STRIP-unset}" >> "$PNPM_LOG"
    mkdir -p "$GLOBAL_BIN"
    printf '#!/usr/bin/env bash\\necho "nsh %s (abc1234)"\\n' "${3##*@}" > "$GLOBAL_BIN/nsh"
    chmod +x "$GLOBAL_BIN/nsh"
    ;;
  *) exit 99 ;;
esac
"""

# Stands in for nsh: prints its version, or its arguments and the lockfile nsh's workspace starts from.
FAKE_NSH = """#!/usr/bin/env bash
if [ "$1" = --version ]; then
  echo "{version_line}"
  exit 0
fi
echo "args: $*"
cat .nsh/rust/Cargo.lock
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
        for script in ("nsh-cli.sh", "nsh.sh"):
            shutil.copy2(SCRIPTS_DIR / script, self.tmp / "scripts" / script)
        (self.tmp / "Cargo.lock").write_text(CARGO_LOCK, encoding="utf-8")
        self.global_bin = self.tmp / "global-bin"
        self.pnpm_log = self.tmp / "pnpm.log"
        make_executable(self.tmp / "fake-bin" / "pnpm", FAKE_PNPM)

    def install_nsh(self, version_line: str) -> None:
        make_executable(self.global_bin / "nsh", FAKE_NSH.format(version_line=version_line))

    def run_nsh_cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(self.tmp / "scripts" / "nsh-cli.sh"), *args],
            cwd=self.tmp,
            capture_output=True,
            text=True,
            check=False,
            env={
                "PATH": f"{self.tmp / 'fake-bin'}:/usr/bin:/bin",
                "GLOBAL_BIN": str(self.global_bin),
                "PNPM_LOG": str(self.pnpm_log),
            },
        )

    def test_runs_nsh_through_nsh_sh_when_it_is_the_locked_version(self) -> None:
        self.install_nsh("nsh 0.6.1 (abc1234)")
        proc = self.run_nsh_cli("package", "--target", "macos")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("args: package --target macos", proc.stdout)
        self.assertEqual(
            (self.tmp / ".nsh" / "rust" / "Cargo.lock").read_text(encoding="utf-8"), CARGO_LOCK
        )

    def test_refuses_an_nsh_of_another_version(self) -> None:
        self.install_nsh("nsh 0.6.10 (abc1234)")
        proc = self.run_nsh_cli("package")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("is nsh 0.6.10 (abc1234), not nsh 0.6.1", proc.stderr)
        self.assertIn("pnpm nsh:install", proc.stderr)
        self.assertNotIn("args:", proc.stdout)

    def test_refuses_when_nsh_is_not_installed(self) -> None:
        proc = self.run_nsh_cli("run")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("nsh CLI not found", proc.stderr)
        self.assertIn("pnpm nsh:install", proc.stderr)

    def test_install_builds_the_locked_nsh_cli_without_stripping(self) -> None:
        proc = self.run_nsh_cli("install")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(
            self.pnpm_log.read_text(encoding="utf-8"), "add crate:nsh-cli@0.6.1 strip=false\n"
        )
        self.assertIn("nsh 0.6.1", proc.stdout)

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
