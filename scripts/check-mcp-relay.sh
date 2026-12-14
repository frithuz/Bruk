#!/usr/bin/env bash
set -euo pipefail

# Checks that a packaged Bruk answers `--bruk-mcp-relay <socket>` as the relay to Bruk's own MCP
# server, which agents start for subagents' tools, rather than starting the app. Started that way
# with a socket that doesn't exist, the relay says it couldn't reach Bruk and exits with 1 at once.
# A build whose entry point doesn't look for the flag starts the app instead, which would open a
# second Bruk for every session with subagents: it doesn't exit in time and is stopped, or exits
# some other way, and the check fails.
#
# Usage: check-mcp-relay.sh [<binary>] [<seconds to wait, fractions allowed>]

BINARY="${1:-$(python3 "$(dirname "${BASH_SOURCE[0]}")/channel.py" executable ".nsh/out/Bruk Dev.app")}"
WAIT_SECONDS="${2:-30}"

if [ ! -f "$BINARY" ] || [ ! -x "$BINARY" ]; then
  echo "error: no executable at $BINARY" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

socket="$TMP_DIR/missing.sock"
# Python runs the binary rather than Bash: macOS's Bash 3.2 has no setsid and no clock finer than
# a second, and a job it starts in the background shares the script's process group, so it
# couldn't stop what the binary started without stopping itself. Python starts the binary in a
# session of its own, whose process group it kills and reaps as a whole should the binary not
# exit in time, and writes the binary's exit status, or "timeout", to the outcome file. The binary
# gets a Bruk folder of its own, should it start the app after all.
HOME="$TMP_DIR" CFFIXED_USER_HOME="$TMP_DIR" BRUK_HOME="$TMP_DIR/home" BRUK_MCP_TOKEN="release-check" \
  python3 - "$WAIT_SECONDS" "$TMP_DIR" "$BINARY" --bruk-mcp-relay "$socket" >"$TMP_DIR/outcome" <<'PY'
import os
import signal
import subprocess
import sys

wait_seconds, tmp_dir, *command = sys.argv[1:]
try:
    timeout = float(wait_seconds)
except ValueError:
    sys.exit(f"error: {wait_seconds!r} isn't a number of seconds to wait")

# Stopping the check, as a cancelled job does, stops the binary too.
signal.signal(signal.SIGTERM, lambda *_: sys.exit(128 + signal.SIGTERM))
with open(os.path.join(tmp_dir, "stdout"), "wb") as stdout, open(
    os.path.join(tmp_dir, "stderr"), "wb"
) as stderr:
    proc = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=stdout,
        stderr=stderr,
        start_new_session=True,
    )
try:
    status = proc.wait(timeout=timeout)
    # A binary killed by a signal reads as Bash reports one: 128 plus the signal.
    print(status if status >= 0 else 128 - status)
except subprocess.TimeoutExpired:
    print("timeout")
finally:
    if proc.returncode is None:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()
PY
outcome="$(cat "$TMP_DIR/outcome")"

if [ "$outcome" = timeout ]; then
  echo "error: $BINARY --bruk-mcp-relay was still running after ${WAIT_SECONDS}s: it started the app instead of the relay" >&2
  exit 1
fi
status="$outcome"

expected="bruk-mcp-relay: couldn't reach Bruk at $socket"
if [ "$status" -ne 1 ] || ! grep -qF "$expected" "$TMP_DIR/stderr"; then
  echo "error: $BINARY --bruk-mcp-relay exited with $status without saying \"$expected\": it isn't the relay" >&2
  echo "--- its stderr:" >&2
  cat "$TMP_DIR/stderr" >&2
  exit 1
fi

echo "$BINARY answers --bruk-mcp-relay as the relay to Bruk's own MCP server"
