#!/usr/bin/env bats

setup() {
  cd "$BATS_TEST_DIRNAME/../.."
  export PATH="$BATS_TEST_TMPDIR:$PATH" CALLS="$BATS_TEST_TMPDIR/calls"
  cat > "$BATS_TEST_TMPDIR/cargo" <<'SH'
#!/bin/bash
echo "$* | ${NEXTEST_PROFILE:-default} | $NEXTEST_TEST_THREADS" >> "$CALLS"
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

@test "a partial match stops the help check before any tests run" {
  run bash scripts/check-mcp.sh /bin/sh 0.0.0 protocol typo
  [ "$status" -ne 0 ]
  [[ "$output" == *"expected 2 tests, matched 1"* ]]
  [ "$(wc -l < "$CALLS")" -eq 1 ]
}

@test "the help check runs the verified selection and propagates nextest failures" {
  export NEXTEST_PROFILE=ci-help-desktop VERBOSE=1 RUN_EXIT=100
  run bash scripts/check-mcp.sh /bin/sh 0.0.0 protocol
  [ "$status" -eq 100 ]
  diff -u - "$CALLS" <<'CALLS'
nextest list --message-format json --frozen --workspace --test help --run-ignored only -- --exact protocol | ci-help-desktop | 1
nextest run --frozen --workspace --test help --run-ignored only -- --exact protocol | ci-help-desktop | 1
CALLS
}

@test "normal help runs skip the edited manual fixtures and keep the CI profile" {
  export NEXTEST_PROFILE=ci-help-headless DEBUG=1
  bash scripts/check-mcp.sh /bin/sh
  [ "$(cat "$CALLS")" = "nextest run --frozen --workspace --test help --run-ignored only -- --skip fixture_ | ci-help-headless | 1" ]
}
