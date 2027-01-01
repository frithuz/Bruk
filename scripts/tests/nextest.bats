#!/usr/bin/env bats

setup() {
  cd "$BATS_TEST_DIRNAME/../.."
  export PATH="$BATS_TEST_TMPDIR:$PATH" CALLS="$BATS_TEST_TMPDIR/calls"
  unset CI NEXTEST_PROFILE NEXTEST_TEST_THREADS DEBUG VERBOSE
  cat > "$BATS_TEST_TMPDIR/cargo" <<'SH'
#!/bin/bash
echo "$* | ${NEXTEST_PROFILE:-default} | ${NEXTEST_TEST_THREADS:-profile}" >> "$CALLS"
case "$1 $2" in
  "nextest list")
    cat <<'JSON'
{"rust-suites":{"factory-mcp::help":{"testcases":{
  "protocol":{"ignored":true,"filter-match":{"status":"matches"}},
  "manual::fixture_earlier_page":{"ignored":true,"filter-match":{"status":"mismatch"}}
}}}}
JSON
    ;;
  "nextest run") exit "${RUN_EXIT:-0}" ;;
  *) exit 2 ;;
esac
SH
  chmod +x "$BATS_TEST_TMPDIR/cargo"
  ln -s cargo "$BATS_TEST_TMPDIR/cargo-nextest"
}

@test "plain runs use the local or CI profile's thread budget" {
  bash scripts/nextest.sh --workspace
  CI=false VERBOSE=1 bash scripts/nextest.sh --workspace
  DEBUG=1 bash scripts/nextest.sh --workspace
  CI=true bash scripts/nextest.sh --workspace
  diff -u - "$CALLS" <<'CALLS'
nextest run --workspace | default | profile
nextest run --workspace | verbose | profile
nextest run --workspace | debug | profile
nextest run --workspace | ci | profile
CALLS
}

@test "shared tasks select their JUnit profile only on CI" {
  CI=false bash scripts/nextest.sh --ci-profile ci-archive --test archive
  CI=true bash scripts/nextest.sh --ci-profile ci-archive --test archive
  diff -u - "$CALLS" <<'CALLS'
nextest run --test archive | default | profile
nextest run --test archive | ci-archive | profile
CALLS
}

@test "a partial match stops the help check before any tests run" {
  run bash scripts/check-mcp.sh /bin/sh 0.0.0 protocol typo
  [ "$status" -ne 0 ]
  [[ "$output" == *"expected 2 tests, matched 1"* ]]
  [ "$(wc -l < "$CALLS")" -eq 1 ]
}

@test "the help check runs the verified selection and propagates nextest failures" {
  export CI=true NEXTEST_PROFILE=ci-help-desktop NEXTEST_TEST_THREADS=3 VERBOSE=1 RUN_EXIT=100
  run bash scripts/check-mcp.sh /bin/sh 0.0.0 protocol
  [ "$status" -eq 100 ]
  diff -u - "$CALLS" <<'CALLS'
nextest list --message-format json --frozen --workspace --test help --run-ignored only -- --exact protocol | ci-help-desktop | 3
nextest run --frozen --workspace --test help --run-ignored only -- --exact protocol | ci-help-desktop | 3
CALLS
}

@test "normal help runs skip the edited manual fixtures and keep the CI profile" {
  export NEXTEST_PROFILE=ci-help-headless DEBUG=1
  bash scripts/check-mcp.sh /bin/sh
  [ "$(cat "$CALLS")" = "nextest run --frozen --workspace --test help --run-ignored only -- --skip fixture_ | ci-help-headless | profile" ]
}
