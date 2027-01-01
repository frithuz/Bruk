#!/usr/bin/env bats

setup() {
  local root="$BATS_TEST_DIRNAME/../.."
  cd "$BATS_TEST_TMPDIR"
  mkdir scripts .config
  cp "$root/scripts/"{nextest,check-mcp}.sh scripts/
  cp "$root/.config/nextest-record.toml" .config/
  real_path=$PATH
  export PATH="$BATS_TEST_TMPDIR:$PATH" CALLS="$BATS_TEST_TMPDIR/calls"
  unset CI NEXTEST_PROFILE NEXTEST_TEST_THREADS NEXTEST_USER_CONFIG_FILE DEBUG VERBOSE RUN_ID RUN_EXIT
  cat > "$BATS_TEST_TMPDIR/cargo" <<'SH'
#!/bin/bash
echo "$* | ${NEXTEST_PROFILE:-default} | ${NEXTEST_TEST_THREADS:-profile}" >> "$CALLS"
echo "${NEXTEST_USER_CONFIG_FILE:-none}" >> "$CALLS.config"
case "$1 $2" in
  "nextest list")
    cat <<'JSON'
{"rust-suites":{"factory-mcp::help":{"testcases":{
  "protocol":{"ignored":true,"filter-match":{"status":"matches"}},
  "manual::fixture_earlier_page":{"ignored":true,"filter-match":{"status":"mismatch"}}
}}}}
JSON
    ;;
  "nextest run")
    if [[ -n "${RUN_ID:-}" ]]; then
      printf '<testsuites name="nextest-run" uuid="%s"/>\n' "$RUN_ID" > target/nextest/ci/junit.xml
    fi
    exit "${RUN_EXIT:-0}"
    ;;
  "nextest store") exit 1 ;;
  *) exit 2 ;;
esac
SH
  chmod +x "$BATS_TEST_TMPDIR/cargo"
  ln -s cargo "$BATS_TEST_TMPDIR/cargo-nextest"
}

@test "local runs collect Cargo timings and use the selected profile's thread budget" {
  bash scripts/nextest.sh --workspace
  CI=false VERBOSE=1 bash scripts/nextest.sh --workspace
  DEBUG=1 bash scripts/nextest.sh --workspace
  CI=true bash scripts/nextest.sh --workspace
  diff -u - "$CALLS" <<'CALLS'
nextest run --timings --workspace | local | profile
nextest run --timings --workspace | verbose | profile
nextest run --timings --workspace | debug | profile
nextest run --workspace | ci | profile
CALLS
  [ "$(sort -u "$CALLS.config")" = "$PWD/.config/nextest-record.toml" ]
}

@test "shared tasks use the local profile outside CI" {
  CI=false bash scripts/nextest.sh --ci-profile ci-archive --test archive
  CI=true bash scripts/nextest.sh --ci-profile ci-archive --test archive
  diff -u - "$CALLS" <<'CALLS'
nextest run --timings --test archive | local | profile
nextest run --test archive | ci-archive | profile
CALLS
}

@test "explicit user settings and build-only invocations keep their configuration" {
  export NEXTEST_USER_CONFIG_FILE=custom.toml
  bash scripts/nextest.sh --workspace -- --profile timings
  CI=true bash scripts/nextest.sh --workspace --no-run --timings
  CI=true bash scripts/nextest.sh -P verbose
  diff -u <(printf '%s\n' custom.toml custom.toml custom.toml) "$CALLS.config"
}

@test "only add Cargo timings to builds that did not already request them" {
  bash scripts/nextest.sh --profile timings --timings
  bash scripts/nextest.sh -Pdebug --timings=html
  bash scripts/nextest.sh --archive-file tests.tar.zst
  bash scripts/nextest.sh --binaries-metadata=tests.json
  bash scripts/nextest.sh --no-run
  bash scripts/nextest.sh --workspace -- --timings
  diff -u - "$CALLS" <<'CALLS'
nextest run --profile timings --timings | local | profile
nextest run -Pdebug --timings=html | local | profile
nextest run --archive-file tests.tar.zst | local | profile
nextest run --binaries-metadata=tests.json | local | profile
nextest run --timings --no-run | local | profile
nextest run --timings --workspace -- --timings | local | profile
CALLS
  [ "$(sed -n '5p' "$CALLS.config")" = none ]
}

@test "a build failure cannot export a previous run or replace its trace" {
  mkdir -p target/nextest/ci
  echo '<testsuites name="nextest-run" uuid="1234"/>' > target/nextest/ci/junit.xml
  echo prior > target/nextest/ci/trace.json
  export RUN_EXIT=101
  run bash scripts/nextest.sh --profile ci
  [ "$status" -eq 101 ]
  [ "$(wc -l < "$CALLS")" -eq 1 ]
  [ "$(cat target/nextest/ci/trace.json)" = prior ]
}

@test "a trace export failure discards stale data and preserves nextest's exit code" {
  mkdir -p target/nextest/ci
  export RUN_ID=01234567-89ab-cdef-0123-456789abcdef RUN_EXIT=100
  echo prior > target/nextest/ci/trace.json
  run bash scripts/nextest.sh --profile=ci
  [ "$status" -eq 100 ]
  grep -F "nextest store export-chrome-trace $RUN_ID --group-by slot" "$CALLS"
  [[ "$output" == *"warning:"* ]]
  [ ! -e target/nextest/ci/trace.json ]
}

@test "real nextest pairs each JUnit report with its slot trace, even for failed tests" {
  export PATH="$real_path" XDG_STATE_HOME="$PWD/state" CARGO_TARGET_DIR="$PWD/build"
  export CARGO_BUILD_JOBS=3 NEXTEST_TEST_THREADS=3
  mkdir -p sample/src
  printf '[workspace]\nmembers = ["sample"]\nresolver = "3"\n' > Cargo.toml
  printf '[package]\nname = "sample"\nversion = "0.1.0"\nedition = "2024"\n' > sample/Cargo.toml
  printf '#[test] fn passes() {}\n#[test] fn fails() { panic!("expected"); }\n' > sample/src/lib.rs
  cat > .config/nextest.toml <<'TOML'
[profile.local.junit]
path = "junit.xml"
[profile.timings]
inherits = "local"
[profile.ci-archive]
inherits = "timings"
TOML
  bash scripts/nextest.sh --offline passes
  [ -s "$CARGO_TARGET_DIR/cargo-timings/cargo-timing.html" ]
  (cd sample && CI=true bash ../scripts/nextest.sh --ci-profile ci-archive --offline passes)
  run bash scripts/nextest.sh --profile timings --offline fails
  [ "$status" -eq 100 ]
  for profile in local ci-archive timings; do
    dir="target/nextest/$profile"
    id=$(jq -er '.otherData.run_id' "$dir/trace.json")
    grep -F "uuid=\"$id\"" "$dir/junit.xml"
    jq -e --arg profile "$profile" '
      .otherData.profile_name == $profile and
      any(.traceEvents[]; .name == "thread_name" and .args.name == "slot-0") and
      any(.traceEvents[]; .cat == "test" and .ph == "E" and
        .args.result.status == (if $profile == "timings" then "fail" else "pass" end))
    ' "$dir/trace.json"
  done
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
