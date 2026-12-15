#!/usr/bin/env bash
# Linux Clippy and the local test:core shortcut cover the same domain and module crates.
set -euo pipefail

case "${1:-}" in
  clippy) cmd=(cargo clippy) ;;
  test) cmd=(bash scripts/nextest.sh) ;;
  *) echo "usage: $0 <clippy|test> [arguments...]" >&2; exit 2 ;;
esac
shift

exec "${cmd[@]}" --workspace \
  --exclude factory-app --exclude factory-desktop --exclude factory-fonts \
  --exclude factory-nsh-runners --exclude factory-store --exclude 'factory-ui-*' \
  --exclude factory-updater "$@"
