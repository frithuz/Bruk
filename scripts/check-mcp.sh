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
tests=(cargo test --frozen --workspace --test help -- --ignored --test-threads=1)
if (($#)); then
  # libtest succeeds if a filter matches no tests. Check each name even when
  # the rest of the selection is valid.
  available="$("${tests[@]}" --list --format terse)"
  for name in "$@"; do
    if [[ ! "$name" =~ ^[a-zA-Z0-9_:]+$ ]] || ! grep -Fxq -- "$name: test" <<< "$available"; then
      echo "error: unknown help test $name" >&2
      exit 2
    fi
  done
  exec "${tests[@]}" --exact "$@"
fi
exec "${tests[@]}" --skip fixture_
