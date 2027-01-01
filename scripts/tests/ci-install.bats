#!/usr/bin/env bats

setup() {
  installer="$BATS_TEST_DIRNAME/../ci-install.sh"
  export GITHUB_ACTIONS=true PATH="$BATS_TEST_TMPDIR:$PATH"
  unset PNPR_TOKEN PNPM_CONFIG_NPMRC_AUTH_FILE INSTALL_EXIT
  cd "$BATS_TEST_TMPDIR"
  cat > pnpm <<'SH'
#!/usr/bin/env bash
set -eu
[[ -z ${PNPR_TOKEN+x} ]]
echo "$*"
if [[ -n ${PNPM_CONFIG_NPMRC_AUTH_FILE:-} ]]; then
  echo "$PNPM_CONFIG_NPMRC_AUTH_FILE" > auth-path
  grep -Fxq '//registry.frithuz.dev/:_authToken=read-token' "$PNPM_CONFIG_NPMRC_AUTH_FILE"
fi
exit "${INSTALL_EXIT:-0}"
SH
  chmod +x pnpm
}

@test "CI authenticates only the frozen install and removes credentials even if it fails" {
  export PNPR_TOKEN=$'read-token\r\n'
  for code in 0 17; do
    export INSTALL_EXIT="$code"
    rm -f auth-path
    run bash "$installer"
    [ "$status" -eq "$code" ]
    [ "$output" = "install --frozen-lockfile --ignore-scripts" ]
    [ -s auth-path ]
    [ ! -e "$(cat auth-path)" ]
  done
}

@test "a fork checkout uses public registries without credentials" {
  run bash "$installer"
  [ "$status" -eq 0 ]
  [ "${lines[1]}" = "config delete --location=project registries" ]
  [ "${lines[2]}" = "install --frozen-lockfile --ignore-scripts" ]
  [ ! -e auth-path ]
}
