#!/usr/bin/env bats

load repo

setup() {
  setup_test_repo
  verifier="$scripts/../.agents/bruk/scripts/verify-workspace.sh"
  export PATH="$BATS_TEST_TMPDIR:$PATH"
  cat > "$BATS_TEST_TMPDIR/pnpm" <<'SH'
#!/bin/sh
echo "$*" >> "$BATS_TEST_TMPDIR/calls"
case "$1" in
  lint)
    if [ "${LINT_EXIT:-0}" != 0 ]; then echo "tests.rs:2517: unnecessary clone" >&2; fi
    exit "${LINT_EXIT:-0}" ;;
  zizmor) exit "${AUDIT_EXIT:-0}" ;;
  test) echo "test result"; exit "${TEST_EXIT:-0}" ;;
esac
SH
  chmod +x "$BATS_TEST_TMPDIR/pnpm"
}

@test "the verifier runs all repository checks and the workspace suite in order" {
  /bin/bash "$verifier"
  diff -u - "$BATS_TEST_TMPDIR/calls" <<'CALLS'
repo:fmt:check
lint:modules
lint:protocol
repo:lint:nsh
repo:lint:licenses
lint
zizmor
test --frozen --no-fail-fast
CALLS
}

@test "a successful suite cannot mask lint findings" {
  export LINT_EXIT=101
  run /bin/bash "$verifier"
  [ "$status" -eq 101 ]
  [[ "$output" == *"unnecessary clone"*"pnpm lint exited 101"*"test result"* ]]
}

@test "one report includes audit and test failures with their original codes" {
  export AUDIT_EXIT=14 TEST_EXIT=100
  run /bin/bash "$verifier"
  [ "$status" -eq 100 ]
  [[ "$output" == *"pnpm zizmor exited 14"*"pnpm test --frozen --no-fail-fast exited 100"* ]]
  export TEST_EXIT=0
  run /bin/bash "$verifier"
  [ "$status" -eq 101 ]
}

@test "an incomplete suite or missing tool still stops verification" {
  export LINT_EXIT=101 TEST_EXIT=96
  run /bin/bash "$verifier"
  [ "$status" -eq 96 ]
  export LINT_EXIT=127 TEST_EXIT=0
  run -127 /bin/bash "$verifier"
  [[ "$output" != *"test result"* ]]
}

@test "the publication whitespace check includes new files without staging them" {
  printf 'new line with trailing space \n' > 'new file'
  run /bin/bash "$verifier"
  [ "$status" -eq 101 ]
  [[ "$output" == *"new file:1: trailing whitespace"* ]]
  [ "$(git status --porcelain)" = '?? "new file"' ]
}
