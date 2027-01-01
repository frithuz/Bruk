#!/usr/bin/env bats

setup() {
  pipeline="$BATS_TEST_DIRNAME/../ci-pipeline.sh"
  export PATH="$BATS_TEST_TMPDIR:$PATH"
  unset REPORT_PIPELINES PNPR_REPORT_TOKEN PNPM_REMOTE_CACHE_ORG PIPELINE_EXIT
  cat > "$BATS_TEST_TMPDIR/pnpm" <<'SH'
#!/usr/bin/env bash
set -eu
[[ -z ${PNPR_REPORT_TOKEN+x} ]]
echo "$*"
if [[ -n ${PNPM_REMOTE_CACHE_ORG:-} ]]; then
  echo "org=$PNPM_REMOTE_CACHE_ORG"
fi
while (( $# )); do
  if [[ $1 == --npmrc-auth-file ]]; then
    echo "$2" > "$BATS_TEST_TMPDIR/auth-path"
    grep -Fxq '//registry.frithuz.dev/:_authToken=write-token' "$2"
  fi
  shift
done
exit "${PIPELINE_EXIT:-0}"
SH
  chmod +x "$BATS_TEST_TMPDIR/pnpm"
}

@test "a read-only sccache token does not enable pipeline reporting" {
  export SCCACHE_WEBDAV_TOKEN=read-token
  run bash "$pipeline" lint-linux
  [ "$status" -eq 0 ]
  [ "$output" = "pipeline lint-linux --full --offline --ignore-scripts" ]
}

@test "a missing write token warns on main and still runs the checks" {
  export REPORT_PIPELINES=true PNPR_REPORT_TOKEN=""
  run bash "$pipeline" lint-checks
  [ "$status" -eq 0 ]
  [[ "${lines[0]}" == "::warning::PNPR_TOKEN is missing."* ]]
  [ "${lines[1]}" = "pipeline lint-checks --full --offline --ignore-scripts" ]
}

@test "reporting works without sccache and removes the credential after success or failure" {
  unset SCCACHE_WEBDAV_TOKEN
  export REPORT_PIPELINES=true PNPR_REPORT_TOKEN=$'write-token\r\n'
  for code in 0 17; do
    export PIPELINE_EXIT="$code"
    run bash "$pipeline" lint-checks
    [ "$status" -eq "$code" ]
    auth_file="$(cat "$BATS_TEST_TMPDIR/auth-path")"
    [ ! -e "$auth_file" ]
    [ "${lines[0]}" = "pipeline lint-checks --full --offline --ignore-scripts --npmrc-auth-file $auth_file --report-to https://registry.frithuz.dev" ]
    [ "${lines[1]}" = "org=frithuz" ]
    [[ "$output" != *write-token* ]]
  done
}
