#!/usr/bin/env bash
# The build is a separate dependency so a failed help check doesn't hide
# startup failures. Resolve a custom target directory just as Cargo did.
set -euo pipefail
cd "$(dirname "$0")/.."
target=$(cargo metadata --frozen --no-deps --format-version 1 | jq -er .target_directory)
debug="$target${CARGO_BUILD_TARGET:+/$CARGO_BUILD_TARGET}/debug"
version=$(jq -er .version nsh.json)
mode=$1
shift
case "$mode" in
  headless) exec bash scripts/check-mcp.sh "$debug/examples/help" "$version" "$@" ;;
  desktop) exec bash scripts/check-mcp.sh "$debug/factory-desktop" "$version" "$@" ;;
  startup) exec bash scripts/bundle.sh startup dev "$debug/factory-desktop" "$version" "$@" ;;
  *) echo "unknown Dev check: $mode" >&2; exit 2 ;;
esac
