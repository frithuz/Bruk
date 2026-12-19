#!/usr/bin/env bash
# Use the checkout's Cargo configuration even if called from another directory.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
caller="$PWD"
cd "$root"
exec cargo run --quiet --offline --locked -p factory-bundle -- --from "$caller" "$@"
