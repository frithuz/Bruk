#!/usr/bin/env bats

setup() {
  script="$BATS_TEST_DIRNAME/../db-path.sh"
  export PATH="$BATS_TEST_TMPDIR:$PATH"
  export BRUK_HOME="$BATS_TEST_TMPDIR/Parent Bruk"
  # The cargo utility's filesystem checks run in factory-config/tests/db_path.rs.
  cat > "$BATS_TEST_TMPDIR/cargo" <<'SH'
#!/usr/bin/env bash
[[ "$1 $2 $3 $4 $5 $6 $7 $8" == 'run --quiet --locked -p factory-config --bin bruk-db-path --' ]] || exit 91
shift 8
[[ $# -gt 0 ]] || exit 2
printf '<%s>\n' "$@"
SH
  chmod +x "$BATS_TEST_TMPDIR/cargo"
}

@test "db:path forwards a profile name as one argument" {
  run bash "$script" --dev-profile "My Profile"
  [ "$status" = 0 ]
  [ "$output" = $'<--dev-profile>\n<My Profile>' ]
}

@test "db:path without a target never substitutes BRUK_HOME" {
  run bash "$script"
  [ "$status" = 2 ]
  [ -z "$output" ]
}
