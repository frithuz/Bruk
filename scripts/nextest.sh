#!/usr/bin/env bash
# Runs cargo-nextest with the arguments given (pnpm test, test:core and test:ui). It lists only the
# tests that fail; VERBOSE=1 lists every test, and DEBUG=1 also shows what passing tests printed,
# through the verbose and debug profiles in .config/nextest.toml.
#
#   VERBOSE=1 pnpm test:core
set -euo pipefail

if ! command -v cargo-nextest >/dev/null 2>&1; then
  echo "error: cargo-nextest not found. Run \`pnpm install\`, then run tests through pnpm, as in \`pnpm test\`." >&2
  exit 1
fi

if [[ -n "${DEBUG:-}" ]]; then
  export NEXTEST_PROFILE=debug
elif [[ -n "${VERBOSE:-}" ]]; then
  export NEXTEST_PROFILE=verbose
fi

exec cargo nextest run "$@"
