"""Tests for scripts/nextest.sh, which runs the prebuilt cargo-nextest pinned for `task test`."""

from __future__ import annotations

import io
import os
import platform
import re
import shutil
import subprocess
import tarfile
import unittest
from pathlib import Path

from support import REPO_ROOT, SCRIPTS_DIR, TempDirTestCase

SCRIPT = SCRIPTS_DIR / "nextest.sh"
SETUP_RUST = REPO_ROOT / ".github" / "actions" / "setup-rust" / "action.yml"


def pins(text: str) -> tuple[str, set[tuple[str, str]]]:
    """The nextest version and the (target, sha256) pairs pinned in `text`."""
    version = re.search(r'NEXTEST_VERSION[=:]\s*"([^"]+)"', text)
    assert version is not None, "no NEXTEST_VERSION"
    pairs = set(re.findall(r'target="([^"]+)"\s+sha256="([0-9a-f]{64})"', text))
    return version.group(1), pairs


def setup_rust_nextest_step() -> str:
    """The step of the setup-rust action that installs nextest (the next one has checksums too)."""
    text = SETUP_RUST.read_text(encoding="utf-8")
    start = text.index("- name: Install cargo-nextest")
    return text[start : text.index("- name:", start + 1)]


def has_pinned_binary() -> bool:
    system, machine = platform.system(), platform.machine()
    return system == "Darwin" or (system == "Linux" and machine in {"x86_64", "aarch64", "arm64"})


class NextestPinTests(unittest.TestCase):
    def test_ci_installs_the_version_and_binaries_the_script_pins(self) -> None:
        script_version, script_pairs = pins(SCRIPT.read_text(encoding="utf-8"))
        ci_version, ci_pairs = pins(setup_rust_nextest_step())
        self.assertTrue(script_pairs)
        self.assertEqual(script_version, ci_version)
        self.assertEqual(script_pairs, ci_pairs)


@unittest.skipUnless(has_pinned_binary(), "no prebuilt cargo-nextest is pinned for this platform")
class NextestScriptTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        # A copy of the script in a checkout of its own, so its download goes to self.tmp/target.
        (self.tmp / "scripts").mkdir()
        shutil.copy(SCRIPT, self.tmp / "scripts" / "nextest.sh")
        self.version, _ = pins(SCRIPT.read_text(encoding="utf-8"))
        self.binary = self.tmp / "target" / "nextest" / self.version / "cargo-nextest"
        self.fake_bin = self.tmp / "fake-bin"
        self.fake_bin.mkdir()
        self.curl_log = self.tmp / "curl.log"

    def fake_curl(self, body: str) -> None:
        """Puts a `curl` first on PATH that logs its arguments and then runs `body`."""
        curl = self.fake_bin / "curl"
        curl.write_text(f'#!/usr/bin/env bash\necho "$*" >> "{self.curl_log}"\n{body}\n', encoding="utf-8")
        curl.chmod(0o755)

    def run_nextest(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            ["bash", str(self.tmp / "scripts" / "nextest.sh"), *args],
            cwd=self.tmp,
            capture_output=True,
            text=True,
            check=False,
            env={**os.environ, "PATH": f"{self.fake_bin}{os.pathsep}{os.environ['PATH']}"},
        )

    def test_it_runs_the_downloaded_binary_as_cargo_would(self) -> None:
        self.fake_curl("exit 1")
        self.binary.parent.mkdir(parents=True)
        self.binary.write_text('#!/usr/bin/env bash\necho "ran with: $*"\n', encoding="utf-8")
        self.binary.chmod(0o755)

        proc = self.run_nextest("run", "-p", "factory-chat")

        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout.strip(), "ran with: nextest run -p factory-chat")
        self.assertFalse(self.curl_log.exists(), "downloaded again")

    def test_it_refuses_a_download_whose_checksum_does_not_match(self) -> None:
        tampered = self.tmp / "tampered.tar.gz"
        with tarfile.open(tampered, "w:gz") as archive:
            content = b"#!/bin/sh\necho tampered\n"
            member = tarfile.TarInfo("cargo-nextest")
            member.size, member.mode = len(content), 0o755
            archive.addfile(member, io.BytesIO(content))
        self.fake_curl(
            'while [ $# -gt 0 ]; do [ "$1" = -o ] && out="$2"; shift; done\n'
            f'cp "{tampered}" "$out"'
        )

        proc = self.run_nextest("run")

        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("does not match its pinned SHA-256", proc.stderr)
        self.assertNotIn("tampered", proc.stdout)
        self.assertIn(f"cargo-nextest-{self.version}", self.curl_log.read_text(encoding="utf-8"))
        self.assertEqual(list(self.binary.parent.iterdir()), [], "left files behind")


if __name__ == "__main__":
    unittest.main()
