"""Tests for scripts/check-mcp-relay.sh, which the release workflow runs on the packaged app."""

from __future__ import annotations

import os
import time
import unittest
from pathlib import Path

from support import TempDirTestCase, run_script


class CheckMcpRelayTests(TempDirTestCase):
    def fake_binary(self, body: str) -> Path:
        """An executable `Bruk` that runs `body` with bash."""
        path = self.tmp / "Bruk.app" / "Contents" / "MacOS" / "Bruk"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/usr/bin/env bash\n" + body, encoding="utf-8")
        path.chmod(0o755)
        return path

    def check(self, binary: Path, wait_seconds: str = "10"):
        return run_script("check-mcp-relay.sh", str(binary), wait_seconds, cwd=self.tmp)

    def test_passes_when_the_binary_answers_as_the_relay(self) -> None:
        # As the relay does: the flag first, the socket next, the token in the environment.
        binary = self.fake_binary(
            '[ "$1" = --bruk-mcp-relay ] || exit 3\n'
            '[ -n "$BRUK_MCP_TOKEN" ] || { echo "bruk-mcp-relay: BRUK_MCP_TOKEN isn\'t set" >&2; exit 2; }\n'
            '[ -e "$2" ] && exit 4\n'
            'echo "bruk-mcp-relay: couldn\'t reach Bruk at $2: No such file or directory (os error 2)" >&2\n'
            "exit 1\n"
        )
        proc = self.check(binary)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("answers --bruk-mcp-relay as the relay", proc.stdout)

    def test_fails_and_stops_a_binary_that_starts_the_app_instead(self) -> None:
        marker = self.tmp / "still-running"
        binary = self.fake_binary(
            f'trap "" TERM\nwhile true; do touch "{marker}"; sleep 0.1; done\n'
        )
        started = time.monotonic()
        proc = self.check(binary, "1")
        self.assertLess(time.monotonic() - started, 10)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("still running after 1s", proc.stderr)
        # The script stopped it: nothing touches the marker any more.
        marker.unlink(missing_ok=True)
        time.sleep(0.5)
        self.assertFalse(marker.exists(), "the binary was left running")

    def test_fails_when_the_binary_exits_without_relaying(self) -> None:
        proc = self.check(self.fake_binary("exit 0\n"))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("exited with 0", proc.stderr)
        self.assertIn("it isn't the relay", proc.stderr)

    def test_fails_on_another_error_with_the_relays_exit_code(self) -> None:
        proc = self.check(self.fake_binary('echo "unknown option $1" >&2\nexit 1\n'))
        self.assertEqual(proc.returncode, 1)
        self.assertIn("exited with 1", proc.stderr)
        self.assertIn("unknown option --bruk-mcp-relay", proc.stderr)

    def test_fails_without_a_binary(self) -> None:
        proc = self.check(self.tmp / "missing" / "Bruk")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("no executable at", proc.stderr)

    def test_keeps_the_binary_away_from_the_users_bruk_folder(self) -> None:
        seen = self.tmp / "seen-home"
        binary = self.fake_binary(
            f'printf "%s" "$BRUK_HOME" > "{seen}"\n'
            'echo "bruk-mcp-relay: couldn\'t reach Bruk at $2: gone" >&2\n'
            "exit 1\n"
        )
        proc = self.check(binary)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        home = seen.read_text(encoding="utf-8")
        self.assertTrue(home, "BRUK_HOME wasn't set")
        self.assertNotEqual(home, os.environ.get("BRUK_HOME", ""))
        self.assertFalse(Path(home).exists(), "the check's folder was left behind")


if __name__ == "__main__":
    unittest.main()
