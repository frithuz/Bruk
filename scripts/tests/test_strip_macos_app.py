"""Tests for scripts/strip-macos-app.sh, which the packaging tasks and the release workflow run on the app."""

from __future__ import annotations

import json
import os
import plistlib
from pathlib import Path

from support import REPO_ROOT, TempDirTestCase, run_script

# What `nm -ap` lists for an executable with a debug map: a source file's stabs, an object file's
# OSO entry and a symbol. The fake xcrun's nm prints the fake executable, and its strip drops the
# OSO lines, as Xcode's strip -S drops the stabs.
UNSTRIPPED = (
    "0000000000000000 - 00 0000    SO /build/crates/factory-app/src/\n"
    "0000000065a0c3b2 - 03 0001   OSO /build/target/release/deps/factory_app-1234.o\n"
    "0000000100001000 T _main\n"
)

FAKE_XCRUN = """#!/usr/bin/env bash
echo "xcrun $*" >> "$FAKE_LOG"
tool="$1"
shift
case "$tool" in
  nm)
    [ "$1" = -ap ] || exit 2
    cat "$2"
    ;;
  strip)
    [ "$1" = -S ] || exit 2
    if [ -n "${FAKE_STRIP_FAILS:-}" ]; then
      echo "strip: can't open file: $2" >&2
      exit 1
    fi
    echo "strip: warning: changes being made to the file will invalidate the code signature in: $2" >&2
    if [ -n "${FAKE_STRIP_SAYS:-}" ]; then
      echo "$FAKE_STRIP_SAYS" >&2
    fi
    if [ -z "${FAKE_STRIP_KEEPS:-}" ]; then
      awk '$5 != "OSO"' "$2" > "$2.stripped"
      cat "$2.stripped" > "$2"
      rm "$2.stripped"
    fi
    ;;
  *)
    exit 2
    ;;
esac
"""

FAKE_CODESIGN = """#!/usr/bin/env bash
echo "codesign $*" >> "$FAKE_LOG"
"""


class StripMacosAppTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        for name, body in (("xcrun", FAKE_XCRUN), ("codesign", FAKE_CODESIGN)):
            path = bin_dir / name
            path.write_text(body, encoding="utf-8")
            path.chmod(0o755)
        self.log = self.tmp / "calls.log"
        self.env = {
            "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
            "FAKE_LOG": str(self.log),
        }
        self.bundle = self.tmp / "out" / "Bruk Dev.app"
        self.executable = self.bundle / "Contents" / "MacOS" / "BrukDev"

    def make_bundle(self) -> None:
        (self.bundle / "Contents").mkdir(parents=True)
        (self.bundle / "Contents" / "Info.plist").write_bytes(
            plistlib.dumps({"CFBundleExecutable": self.executable.name})
        )

    def fake_app(self, nm_output: str = UNSTRIPPED) -> None:
        self.make_bundle()
        contents = self.bundle / "Contents"
        config = json.loads((REPO_ROOT / "nsh.json").read_text())
        (contents / "Info.plist").write_bytes(plistlib.dumps(dict(
            CFBundleExecutable=self.executable.name, CFBundleIconFile="AppIcon",
            CFBundleDisplayName=config["name"], CFBundleName=config["name"],
            CFBundleIdentifier=config["id"], CFBundleShortVersionString=config["version"],
            CFBundleVersion=str(config["build"]),
        )))
        resources = contents / "Resources"
        (resources / "nsh").mkdir(parents=True)
        (resources / "AppIcon.icns").write_text("icon")
        (resources / "nsh/app.json").write_text(json.dumps(config))
        self.executable.parent.mkdir(parents=True)
        self.executable.write_text(nm_output + "BRUK-CHANNEL:dev!\n", encoding="utf-8")
        self.executable.chmod(0o755)

    def strip(self, **env: str):
        return run_script(
            "strip-macos-app.sh", str(self.bundle), cwd=self.tmp, env={**self.env, **env}
        )

    def calls(self) -> list[str]:
        if not self.log.exists():
            return []
        return self.log.read_text(encoding="utf-8").splitlines()

    def test_strips_the_executable_and_signs_the_bundle_again(self) -> None:
        self.fake_app()
        proc = self.strip()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertNotIn("OSO", self.executable.read_text(encoding="utf-8"))
        self.assertIn("_main", self.executable.read_text(encoding="utf-8"))
        self.assertEqual(
            self.calls(),
            [
                f"xcrun nm -ap {self.executable}",
                f"xcrun strip -S {self.executable}",
                f"xcrun nm -ap {self.executable}",
                "codesign --force --sign - "
                "--preserve-metadata=identifier,entitlements,requirements,flags,runtime "
                f"--timestamp=none {self.bundle}",
            ],
        )
        self.assertIn("(1 debug map entries before, none after)", proc.stdout)
        # Stripping breaks the signature on purpose, so strip's warning about it isn't shown.
        self.assertNotIn("invalidate the code signature", proc.stderr)

    def test_shows_what_else_strip_says(self) -> None:
        self.fake_app()
        proc = self.strip(FAKE_STRIP_SAYS="strip: warning: something else")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("strip: warning: something else", proc.stderr)

    def test_signs_an_executable_that_has_no_debug_map_again_too(self) -> None:
        self.fake_app("0000000100001000 T _main\n")
        proc = self.strip()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("(0 debug map entries before, none after)", proc.stdout)
        self.assertTrue(self.calls()[-1].startswith("codesign --force --sign - "))

    def test_fails_without_signing_when_entries_remain(self) -> None:
        self.fake_app()
        proc = self.strip(FAKE_STRIP_KEEPS="1")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("still has 1 debug map entries (OSO stabs) after stripping", proc.stderr)
        self.assertFalse(any(call.startswith("codesign") for call in self.calls()))

    def test_fails_without_signing_when_strip_fails(self) -> None:
        self.fake_app()
        proc = self.strip(FAKE_STRIP_FAILS="1")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("strip: can't open file", proc.stderr)
        self.assertIn("couldn't strip the debug info from", proc.stderr)
        self.assertFalse(any(call.startswith("codesign") for call in self.calls()))

    def test_fails_without_an_executable(self) -> None:
        self.make_bundle()
        proc = self.strip()
        self.assertEqual(proc.returncode, 1)
        self.assertIn(f"no executable at {self.executable}", proc.stderr)
        self.assertEqual(self.calls(), [])

    def test_fails_without_a_bundle(self) -> None:
        proc = self.strip()
        self.assertEqual(proc.returncode, 1)
        self.assertIn(f"app bundle not found at {self.bundle}", proc.stderr)
        self.assertEqual(self.calls(), [])


if __name__ == "__main__":
    import unittest

    unittest.main()
