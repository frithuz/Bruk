#!/usr/bin/env bash
# Run the external help tests against one selected binary, including a
# sandbox-exec wrapper. Rebuild checks can select edited-manual cases by name.
set -euo pipefail

if [[ $# == 0 || ! -f "$1" || ! -x "$1" ]]; then
  echo "usage: $0 EXECUTABLE [VERSION [EXACT_TEST ...]]" >&2
  exit 2
fi
export BRUK_MCP_EXE="$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")"
export BRUK_MCP_VERSION="${2:-0.0.0}"
shift
if (($#)); then shift; fi

cd "$(dirname "$0")/.."
# Only factory-mcp has a test named help. Selecting it through the workspace keeps the features the
# workspace's test build uses, so Cargo reuses that build.
export NEXTEST_TEST_THREADS=1
tests=(--frozen --workspace --test help --run-ignored only)
if (($#)); then
  for name in "$@"; do
    if [[ ! "$name" =~ ^[a-zA-Z0-9_:]+$ ]]; then
      echo "error: invalid help test name $name" >&2
      exit 2
    fi
  done
  exec bash scripts/nextest.sh --expect-count "$#" "${tests[@]}" -- --exact "$@"
fi
exec bash scripts/nextest.sh "${tests[@]}" -- --skip fixture_
