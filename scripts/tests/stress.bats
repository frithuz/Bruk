#!/usr/bin/env bats
# Tests for scripts/stress.sh (pnpm test:stress), against a stand-in for cargo that records how
# it's run and prints what a nextest stress run prints. Run them with the other script tests
# (pnpm test:scripts), or alone: pnpm exec bats scripts/tests/stress.bats.

SCRIPT="$BATS_TEST_DIRNAME/../stress.sh"

setup() {
  BIN="$BATS_TEST_TMPDIR/bin"
  mkdir -p "$BIN"
  export CALLS="$BATS_TEST_TMPDIR/calls"
  export CARGO_TARGET_DIR="$BATS_TEST_TMPDIR/target"
  : >"$CALLS"
  unset BRUK_JITTER BRUK_JITTER_SEED
  # The run's output and exit code, unless a test sets others.
  export RUN_OUTPUT="$BATS_TEST_TMPDIR/run-output" RUN_EXIT=0
  passing_run >"$RUN_OUTPUT"

  # Each copy appends its arguments and its jitter variables, a line each.
  cat >"$BIN/cargo" <<'EOF'
#!/usr/bin/env bash
echo "args: $*" >>"$CALLS"
echo "env: BRUK_JITTER=${BRUK_JITTER-unset} BRUK_JITTER_SEED=${BRUK_JITTER_SEED-unset}" >>"$CALLS"
case " $* " in *" --no-run "*) exit 0 ;; esac
cat "$RUN_OUTPUT"
exit "$RUN_EXIT"
EOF
  printf '#!/bin/sh\nexit 0\n' >"$BIN/cargo-nextest"
  chmod +x "$BIN/cargo" "$BIN/cargo-nextest"
  export PATH="$BIN:$PATH"
}

passing_run() {
  cat <<'EOF'
────────────
 Nextest run ID 0 with nextest profile: default
    Starting 2 tests across 1 binary
────────────
 Stress test iteration 1/2 (00:00:00 elapsed so far, 2 iterations remaining)
 Stress test [   1.000s] iteration 1/2: 2 tests run: 2 passed, 0 skipped
────────────
 Stress test iteration 2/2 (00:00:01 elapsed so far, 1 iteration remaining)
 Stress test [   1.000s] iteration 2/2: 2 tests run: 2 passed, 0 skipped
────────────
     Summary [   2.000s] 2/2 stress run iterations: 2 passed
EOF
}

# A run where flaky fails twice, with jitter seeds 11 and 12, and steady passes. nextest pads the
# iteration and the test's number to the width of their totals.
failing_run() {
  cat <<'EOF'
────────────
 Nextest run ID 0 with nextest profile: default
    Starting 2 tests across 1 binary
────────────
 Stress test iteration 1/2 (00:00:00 elapsed so far, 2 iterations remaining)
        FAIL [   0.500s] [ 1/10] ( 1/12) factory-app::flows flaky
  stdout ───

    running 1 test
    test flaky ... FAILED

  stderr ───
    bruk jitter: pausing up to 10 ms, seed 11; replay with BRUK_JITTER_SEED=11

    thread 'flaky' panicked at tests/flows.rs:9:5:
    the press landed on a view that had gone

 Stress test [   1.000s] iteration 1/2: 2 tests run: 1 passed, 1 failed, 0 skipped
────────────
 Stress test iteration 2/2 (00:00:01 elapsed so far, 1 iteration remaining)
     TIMEOUT [  60.000s] [10/10] (12/12) factory-app::flows flaky
  stderr ───
    bruk jitter: pausing up to 10 ms, seed 12; replay with BRUK_JITTER_SEED=12

 Stress test [  60.000s] iteration 2/2: 2 tests run: 1 passed, 1 failed, 0 skipped
────────────
     Summary [  61.000s] 2/2 stress run iterations: 0 passed, 2 failed
        FAIL [   0.500s] [ 1/10] ( 1/12) factory-app::flows flaky
     TIMEOUT [  60.000s] [10/10] (12/12) factory-app::flows flaky
error: test run failed
EOF
}

stress() {
  run bash "$SCRIPT" "$@"
}

# expect_call <line>: fails unless cargo was run with that line of arguments.
expect_call() {
  if ! grep -qxF "args: $1" "$CALLS"; then
    echo "no call with '$1' in:"
    cat "$CALLS"
    return 1
  fi
}

expect_printed() {
  if [[ "$output" != *"$1"* ]]; then
    echo "expected '$1' in: $output"
    return 1
  fi
}

@test "it builds once, then runs the copies, each its count of times, with jitter on" {
  stress --count 3 --copies 2 -p factory-app --test flows
  [ "$status" -eq 0 ]
  expect_call "nextest run --no-run -p factory-app --test flows"
  [ "$(grep -cxF "args: nextest run --color never --stress-count 3 --no-fail-fast --retries 0 -p factory-app --test flows" "$CALLS")" -eq 2 ]
  [ "$(grep -c "^env: BRUK_JITTER=1 BRUK_JITTER_SEED=unset$" "$CALLS")" -eq 3 ]
  expect_printed "Running 2 copies side by side, each running each test 3 times, with timing jitter."
  expect_printed "No test failed."
  [ -f "$CARGO_TARGET_DIR/stress/copy-1.log" ]
  [ -f "$CARGO_TARGET_DIR/stress/copy-2.log" ]
}

@test "with no arguments it stresses factory-app's test binaries" {
  stress
  [ "$status" -eq 0 ]
  expect_call "nextest run --no-run -p factory-app --test *"
  [ "$(grep -c "stress-count 10 " "$CALLS")" -eq 4 ]
}

@test "--no-jitter leaves the jitter off, and a seed given is kept" {
  BRUK_JITTER=1 BRUK_JITTER_SEED=5 stress --no-jitter --copies 1 --test flows
  [ "$status" -eq 0 ]
  ! grep -q "BRUK_JITTER=1" "$CALLS"
  expect_printed "without timing jitter"

  : >"$CALLS"
  BRUK_JITTER_SEED=5 stress --copies 1 --test flows
  [ "$status" -eq 0 ]
  grep -q "^env: BRUK_JITTER=1 BRUK_JITTER_SEED=5$" "$CALLS"
  expect_printed "with timing jitter, seed 5"
}

@test "failed runs are counted with their seeds, and one's output is shown" {
  failing_run >"$RUN_OUTPUT"
  RUN_EXIT=100 stress --count 2 --copies 2 --test flows
  [ "$status" -eq 1 ]
  expect_printed "  4 of 4 runs failed: factory-app::flows flaky (seeds 11 12 11 12)"
  expect_printed "What a failed run of factory-app::flows flaky printed:"
  expect_printed "the press landed on a view that had gone"
  # The rest of the failures' output stays in the logs.
  [ "$(grep -o "the press landed" <<<"$output" | wc -l)" -eq 1 ]
  [[ "$output" != *"No test failed."* ]]
}

@test "a copy that stops before running its tests says why" {
  printf 'error: could not compile `factory-app`\n' >"$RUN_OUTPUT"
  RUN_EXIT=101 stress --copies 1 --test flows
  [ "$status" -eq 1 ]
  expect_printed "Copy 1 stopped with exit 101"
  expect_printed "error: could not compile"
}

@test "it refuses counts that aren't whole numbers above 0" {
  local args
  for args in "--count 0" "--copies x" "--count"; do
    stress $args
    [ "$status" -eq 2 ]
    expect_printed "usage:"
  done
  [ ! -s "$CALLS" ]
}
