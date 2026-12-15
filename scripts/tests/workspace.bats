#!/usr/bin/env bats

setup() {
  cd "$BATS_TEST_DIRNAME/../.."
  set -o pipefail
}

@test "every crate directory is a workspace member" {
  local members on_disk
  members="$(cargo metadata --locked --offline --no-deps --format-version 1 |
    jq -r '.packages[].name' | LC_ALL=C sort)"
  on_disk="$(cd crates && for dir in */Cargo.toml; do echo "${dir%/Cargo.toml}"; done | LC_ALL=C sort)"
  [ "$members" = "$on_disk" ]
}

@test "the desktop store and views stay independent of the worker" {
  # The store's own tests use real workers. Only normal dependencies reach the desktop.
  local dependents
  dependents="$(cargo tree --offline --locked --target aarch64-apple-darwin \
    -p factory-desktop --features unreleased --edges normal --invert factory-runner --prefix none)"
  grep -q '^factory-app ' <<<"$dependents"
  if grep -Eq '^factory-(store |ui-)' <<<"$dependents"; then
    echo "$dependents"
    return 1
  fi
}

dependents() {
  cargo tree --offline --locked --workspace --target all --invert "$1" --prefix none |
    awk 'NF { print $1 }' | LC_ALL=C sort -u
}

@test "workflow definitions and chat stay independent of the workflow runtime" {
  local crates
  crates="$(dependents factory-workflow-runtime)"
  grep -qx factory-store <<<"$crates"
  grep -qx factory-app <<<"$crates"
  if grep -Eq '^factory-(workflows|chat)$' <<<"$crates"; then
    echo "$crates"
    return 1
  fi
}

@test "only the app and desktop depend on the project, workflow and chat views" {
  local view
  for view in factory-ui-projects factory-ui-workflows factory-ui-chat; do
    [ "$(dependents "$view")" = $'factory-app\nfactory-desktop\n'"$view" ]
  done
}
