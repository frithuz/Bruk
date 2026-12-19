"""Tests for scripts/check-license-notices.py, which the release workflow runs on the packaged app."""

from __future__ import annotations

import os
import subprocess
import sys
import time
import unittest
from pathlib import Path

from support import SCRIPTS_DIR, TempDirTestCase

# What `Bruk license` prints, in short, with made-up versions: the check reads none.
NOTICES = """Bruk includes the fonts, Rust code and other works below, which others made.

====
Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono
SIL Open Font License 1.1
====

Copyright 2020, Braille Institute of America, Inc.

====
The Rust Standard Library
Built into Bruk by rustc 1.2.3 (abcdef012 2026-01-01)
====

The Rust Standard Library is dual-licensed under Apache 2.0 and MIT terms.

====
MIT License (MIT): 2 crates
====

Used by {crates}

Permission is hereby granted, free of charge,
"""

SYNTAXES = """
====
Syntax definitions and themes
Embedded in two-face 1.2.3
====

Covers Rust syntax
"""

SBOM = """{"bomFormat":"CycloneDX","specVersion":"1.6","metadata":{"component":{"version":"1.2.3"}},
           "components":[{"name":"nsh-macos-app","version":"1.2.3"}]}"""


class CheckLicenseNoticesTests(TempDirTestCase):
    def fake_binary(self, body: str) -> Path:
        """An executable `Bruk` that runs `body` with bash."""
        path = self.tmp / "Bruk.app" / "Contents" / "MacOS" / "Bruk"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/usr/bin/env bash\n" + body, encoding="utf-8")
        path.chmod(0o755)
        return path

    def printing(self, notices: str, status: int = 0, sbom: str = SBOM) -> Path:
        """A binary that prints its notices or SBOM on request."""
        (self.tmp / "notices.txt").write_text(notices, encoding="utf-8")
        (self.tmp / "sbom.json").write_text(sbom, encoding="utf-8")
        return self.fake_binary(
            f'if [ "$1" = sbom ] && [ $# -eq 1 ]; then cat "{self.tmp / "sbom.json"}"; exit; fi\n'
            '[ "$1" = license ] && [ $# -eq 1 ] || exit 3\n'
            f'cat "{self.tmp / "notices.txt"}"\n'
            f"exit {status}\n"
        )

    def check(self, binary: Path, wait_seconds: str = "10") -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(SCRIPTS_DIR / "check-license-notices.py"), str(binary), wait_seconds],
            cwd=self.tmp,
            env={
                **os.environ,
                "RELEASE_VERSION": "1.2.3",
                "BRUK_RELEASE_SBOM": str(self.tmp / "release.cdx.json"),
            },
            capture_output=True,
            text=True,
            check=False,
        )

    def test_passes_when_the_binary_prints_the_licenses_of_the_crates_nsh_built_it_from(self) -> None:
        sbom = SBOM + "\r\n"
        proc = self.check(self.printing(NOTICES.format(crates="nsh-macos-app 1.2.3, serde 4.5.6"), sbom=sbom))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("prints the licenses of what it ships", proc.stdout)
        self.assertEqual((self.tmp / "release.cdx.json").read_bytes(), sbom.encode("utf-8"))

    def test_rejects_malformed_sboms_and_the_wrong_build(self) -> None:
        for sbom, error in [
            ("log line\n" + SBOM, "invalid CycloneDX JSON"),
            (SBOM.replace("nsh-macos-app", "factory-desktop"), "doesn't list nsh-macos-app"),
            (SBOM.replace("1.2.3", "0.0.0"), "doesn't identify release 1.2.3"),
        ]:
            with self.subTest(error=error):
                proc = self.check(self.printing(NOTICES.format(crates="nsh-macos-app 1.2.3"), sbom=sbom))
                self.assertEqual(proc.returncode, 1)
                self.assertIn(error, proc.stderr)
                self.assertFalse((self.tmp / "release.cdx.json").exists())

    def test_passes_with_what_the_crates_on_the_list_need(self) -> None:
        notices = NOTICES.format(crates="nsh-macos-app 1.2.3, two-face 4.5.6")
        proc = self.check(self.printing(notices + SYNTAXES))
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_fails_on_a_crate_on_the_list_without_what_it_needs(self) -> None:
        listed = NOTICES.format(crates="nsh-macos-app 1.2.3, two-face 4.5.6")
        proc = self.check(self.printing(listed))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("lists two-face but doesn't print the licenses of the syntax definitions", proc.stderr)

        # A crate that only shares part of its name isn't it.
        proc = self.check(self.printing(NOTICES.format(crates="nsh-macos-app 1.2.3, not-two-face 4.5.6")))
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_fails_without_the_rust_standard_librarys_notices(self) -> None:
        notices = NOTICES.format(crates="nsh-macos-app 1.2.3")
        without = notices.replace(
            "Built into Bruk by rustc 1.2.3 (abcdef012 2026-01-01)\n====\n\n"
            "The Rust Standard Library is dual-licensed under Apache 2.0 and MIT terms.",
            "====\n\nThis build of Bruk was made without the Rust standard library's notices: "
            "rustc 1.2.3 has no COPYRIGHT-library.html",
        )
        self.assertNotEqual(without, notices)
        proc = self.check(self.printing(without))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("doesn't print the Rust standard library's notices", proc.stderr)

    def test_fails_on_another_crates_list(self) -> None:
        # factory-desktop's, as a build that scripts/nsh.sh didn't name nsh's runner to lists.
        proc = self.check(self.printing(NOTICES.format(crates="nsh-platform-macos 1.2.3, serde 4.5.6")))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("doesn't list nsh-macos-app", proc.stderr)

    def test_fails_on_a_build_without_the_crates_list(self) -> None:
        notices = NOTICES.split("====\nMIT")[0] + (
            "This build of Bruk was made without the list of its Rust crates and their licenses: "
            "cargo-about isn't installed\n"
        )
        proc = self.check(self.printing(notices))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("built without the list of its crates", proc.stderr)

    def test_fails_without_the_fonts_license(self) -> None:
        proc = self.check(self.printing("Used by nsh-macos-app 1.2.3\n"))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("doesn't print the Atkinson Hyperlegible fonts' license", proc.stderr)

    def test_fails_when_the_binary_fails(self) -> None:
        binary = self.fake_binary('echo "unknown argument $1" >&2\nexit 2\n')
        proc = self.check(binary)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("exited with 2", proc.stderr)
        self.assertIn("unknown argument license", proc.stderr)

    def test_fails_and_stops_a_binary_that_starts_the_app_instead(self) -> None:
        pid_file = self.tmp / "pid"
        binary = self.fake_binary(
            'trap "" TERM\n'
            f'echo $$ > "{pid_file}.part" && mv "{pid_file}.part" "{pid_file}"\n'
            "while :; do sleep 1; done\n"
        )
        started = time.monotonic()
        proc = self.check(binary, "1")
        self.assertLess(time.monotonic() - started, 15)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("still running after 1s", proc.stderr)
        if pid_file.exists():
            with self.assertRaises(ProcessLookupError):
                os.kill(int(pid_file.read_text(encoding="utf-8")), 0)

    def test_fails_on_a_wait_that_isnt_a_number(self) -> None:
        proc = self.check(self.printing(NOTICES), "soon")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("'soon' isn't a number of seconds to wait", proc.stderr)

    def test_fails_without_a_binary(self) -> None:
        proc = self.check(self.tmp / "missing" / "Bruk")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("no executable at", proc.stderr)

    def test_keeps_the_binary_away_from_the_users_bruk_folder(self) -> None:
        seen = self.tmp / "seen-home"
        (self.tmp / "notices.txt").write_text(
            NOTICES.format(crates="nsh-macos-app 1.2.3"), encoding="utf-8"
        )
        binary = self.fake_binary(
            f'printf "%s" "$BRUK_HOME" > "{seen}"\n'
            f'if [ "$1" = sbom ]; then echo \'{SBOM}\'; exit; fi\n'
            f'cat "{self.tmp / "notices.txt"}"\n'
        )
        proc = self.check(binary)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        home = seen.read_text(encoding="utf-8")
        self.assertTrue(home, "BRUK_HOME wasn't set")
        self.assertNotEqual(home, os.environ.get("BRUK_HOME", ""))
        self.assertFalse(Path(home).exists(), "the check's folder was left behind")


if __name__ == "__main__":
    unittest.main()
