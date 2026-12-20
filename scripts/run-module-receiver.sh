#!/usr/bin/env bash
# Release the Cargo slot before listening, so the same checkout can start Dev.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
receiver="$(pnpm --silent -C crates/factory-test-support build:receiver |
  jq -ers '[.[] | select(.reason == "compiler-artifact" and .target.name == "module-receive" and .executable)
    | .executable] | select(length == 1) | .[0]')"
exec "$receiver" "$@"
