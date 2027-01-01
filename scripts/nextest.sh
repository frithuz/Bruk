#!/usr/bin/env bash
# Runs cargo-nextest with the arguments given. It lists only the
# tests that fail; VERBOSE=1 lists every test, and DEBUG=1 also shows what passing tests printed,
# through the verbose and debug profiles in .config/nextest.toml.
#
#   VERBOSE=1 pnpm test:core
set -euo pipefail

if ! command -v cargo-nextest >/dev/null 2>&1; then
  echo "error: cargo-nextest not found. Run \`pnpm install\`, then run tests through pnpm, as in \`pnpm test\`." >&2
  exit 1
fi

# Some suites run both locally and in CI. Only select their JUnit profile
# in CI, so the same pnpm command still leaves two CPUs free locally.
ci_profile=ci
if [[ ${1:-} == --ci-profile ]]; then
  ci_profile=$2
  shift 2
fi
if [[ -z "${NEXTEST_PROFILE:-}" ]]; then
  if [[ "${CI:-}" == true || "${CI:-}" == 1 ]]; then
    export NEXTEST_PROFILE="$ci_profile"
  elif [[ -n "${DEBUG:-}" ]]; then
    export NEXTEST_PROFILE=debug
  elif [[ -n "${VERBOSE:-}" ]]; then
    export NEXTEST_PROFILE=verbose
  fi
fi

# A misspelled name can go unnoticed when another filter still matches.
# Use only options shared by list and run here.
if [[ ${1:-} == --expect-count ]]; then
  expected=$2
  shift 2
  matched=$(cargo nextest list --message-format json "$@" |
    jq '[."rust-suites"[].testcases[] | select(."filter-match".status == "matches")] | length')
  if [[ "$matched" != "$expected" ]]; then
    echo "error: expected $expected tests, matched $matched: $*" >&2
    exit 1
  fi
fi

exec cargo nextest run "$@"
