#!/usr/bin/env bash
set -euo pipefail

# Checks that a packaged Bruk answers `--bruk-mcp-relay <socket>` as the relay to Bruk's own MCP
# server, which agents start for subagents' tools, rather than starting the app. Started that way
# with a socket that doesn't exist, the relay says it couldn't reach Bruk and exits with 1 at once.
# A build whose entry point doesn't look for the flag starts the app instead, which would open a
# second Bruk for every session with subagents: it doesn't exit in time and is stopped, or exits
# some other way, and the check fails.
#
# Usage: check-mcp-relay.sh [<binary>] [<seconds to wait>]

BINARY="${1:-.nsh/out/Bruk.app/Contents/MacOS/Bruk}"
WAIT_SECONDS="${2:-30}"

if [ ! -f "$BINARY" ] || [ ! -x "$BINARY" ]; then
  echo "error: no executable at $BINARY" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
pid=""
cleanup() {
  if [ -n "$pid" ]; then
    kill -9 "$pid" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

socket="$TMP_DIR/missing.sock"
# A Bruk folder of its own, should the binary start the app after all.
BRUK_HOME="$TMP_DIR/home" BRUK_MCP_TOKEN="release-check" \
  "$BINARY" --bruk-mcp-relay "$socket" </dev/null >"$TMP_DIR/stdout" 2>"$TMP_DIR/stderr" &
pid=$!

deadline=$((SECONDS + WAIT_SECONDS))
while kill -0 "$pid" 2>/dev/null; do
  if [ "$SECONDS" -ge "$deadline" ]; then
    echo "error: $BINARY --bruk-mcp-relay was still running after ${WAIT_SECONDS}s: it started the app instead of the relay" >&2
    exit 1
  fi
  sleep 0.2
done

status=0
wait "$pid" || status=$?
pid=""

expected="bruk-mcp-relay: couldn't reach Bruk at $socket"
if [ "$status" -ne 1 ] || ! grep -qF "$expected" "$TMP_DIR/stderr"; then
  echo "error: $BINARY --bruk-mcp-relay exited with $status without saying \"$expected\": it isn't the relay" >&2
  echo "--- its stderr:" >&2
  cat "$TMP_DIR/stderr" >&2
  exit 1
fi

echo "$BINARY answers --bruk-mcp-relay as the relay to Bruk's own MCP server"
