"""Tests for scripts/check-mcp-relay.sh, which the release workflow runs on the packaged app."""

from __future__ import annotations

import os
import select
import signal
import time
import unittest
from pathlib import Path

from support import TempDirTestCase, run_script


def kill_if_running(pid: int) -> None:
    """Kills a process a failing test left running."""
    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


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
        held = self.tmp / "held"
        os.mkfifo(held)
        # Each process that opens the pipe holds it until it exits: once none does, the pipe ends.
        reader = os.open(held, os.O_RDONLY | os.O_NONBLOCK)
        self.addCleanup(os.close, reader)
        pids = self.tmp / "pids"
        # It ignores SIGTERM, starts a helper in its process group as the app would, and both wait
        # on the pipe, which nothing writes, without using the CPU. Its pids are written whole.
        binary = self.fake_binary(
            'trap "" TERM\n'
            f'exec 3<>"{held}"\n'
            "read -r <&3 &\n"
            f'echo "$$ $!" > "{pids}.part" && mv "{pids}.part" "{pids}"\n'
            "read -r <&3\n"
        )
        # The check stops the binary once the wait is over, which on a busy machine can come before
        # the binary has written its pids: then it's checked again with a longer wait.
        for wait in ("0.5", "2", "8"):
            started = time.monotonic()
            proc = self.check(binary, wait)
            self.assertLess(time.monotonic() - started, float(wait) + 10)
            self.assertEqual(proc.returncode, 1)
            self.assertIn(f"still running after {wait}s", proc.stderr)
            if pids.exists():
                break
        binary_pid, helper_pid = (int(pid) for pid in pids.read_text(encoding="utf-8").split())
        self.addCleanup(kill_if_running, helper_pid)
        self.assertNotEqual(binary_pid, helper_pid)
        # The script killed the binary and reaped it.
        with self.assertRaises(ProcessLookupError):
            os.kill(binary_pid, 0)
        # It killed the helper with it: the pipe ends once the helper has exited too.
        readable, _, _ = select.select([reader], [], [], 10)
        self.assertTrue(readable, "the binary's helper was left running")
        self.assertEqual(os.read(reader, 1), b"")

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

    def test_fails_on_a_wait_that_isnt_a_number(self) -> None:
        proc = self.check(self.fake_binary("exit 1\n"), "soon")
        self.assertEqual(proc.returncode, 1)
        self.assertIn("'soon' isn't a number of seconds to wait", proc.stderr)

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
