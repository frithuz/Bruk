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

# Shared suites use a distinct profile in CI and leave two CPUs free locally.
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
  else
    export NEXTEST_PROFILE=local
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

# An explicit profile takes precedence over NEXTEST_PROFILE. Stop at the
# separator so test filters cannot change the runner's settings.
profile=$NEXTEST_PROFILE
build_only=false
add_timings=true
previous=
for arg in "$@"; do
  case "$arg" in
    --) break ;;
    -h|--help) exec cargo nextest run "$@" ;;
    --no-run) build_only=true ;;
    --timings|--timings=*|--archive-file|--archive-file=*|--binaries-metadata|--binaries-metadata=*)
      add_timings=false ;;
    --profile=*|-P=*) profile=${arg#*=} ;;
    -P?*) profile=${arg#-P} ;;
    *)
      if [[ "$previous" == --profile || "$previous" == -P ]]; then
        profile=$arg
      fi
      ;;
  esac
  previous=$arg
done
case "$profile" in
  local|verbose|debug|timings)
    if [[ "$add_timings" == true ]]; then set -- --timings "$@"; fi
    ;;
  # CI collects Cargo timings during the separate workspace build. A later
  # test invocation would overwrite that report with an incremental build.
  ci|ci-*) ;;
  *) exec cargo nextest run "$@" ;;
esac
if [[ "$build_only" == true ]]; then exec cargo nextest run "$@"; fi

root="$(cd "$(dirname "$0")/.." && pwd)"
export NEXTEST_USER_CONFIG_FILE="${NEXTEST_USER_CONFIG_FILE:-$root/.config/nextest-record.toml}"
reports="$root/target/nextest/$profile"

# The store is shared by all profiles. Match the recording by JUnit's UUID
# and ignore an old report if the build failed before tests could start.
junit_run_id() {
  if [[ -f "$reports/junit.xml" ]]; then
    sed -nE 's/^<testsuites .*uuid="([0-9a-f-]+)".*/\1/p' "$reports/junit.xml"
  fi
}

before=$(junit_run_id)
status=0
cargo nextest run "$@" || status=$?
run_id=$(junit_run_id)
if [[ -z "$run_id" || "$run_id" == "$before" ]]; then
  if (( status == 0 )); then
    echo "warning: no new JUnit run ID for $profile, skipping Perfetto export" >&2
  fi
elif ! cargo nextest store export-chrome-trace "$run_id" --group-by slot -o "$reports/trace.json"; then
  rm -f "$reports/trace.json"
  echo "warning: could not export the Perfetto trace for $profile ($run_id)" >&2
fi
exit "$status"
