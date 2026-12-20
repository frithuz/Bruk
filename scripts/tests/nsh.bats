#!/usr/bin/env bats

load nsh

setup() {
  setup_nsh_checkout
  install_nsh "nsh 0.6.1"
  export NSH_BIN="$PWD/node_modules/.bin/nsh" FAKE_NSH_EXIT=7
  commands=(package build check run dev test)
}

select_workspace() {
  echo "nsh $1"
  case "$1" in
    package|build|check) workspace=.nsh/rust-describe ;;
    run|dev|test) workspace=.nsh/rust ;;
  esac
}

run_nsh() {
  run --separate-stderr bash scripts/nsh.sh "$@"
  echo "$output"
  echo "$stderr"
  [[ $status == 7 && ! -e fallback ]]
}

@test "every nsh command seeds the right workspace with Cargo.lock and receives its arguments" {
  for command in "${commands[@]}"; do
    select_workspace "$command"
    run_nsh "$command" --target macos
    [[ "$(cat arguments)" == "<$command>"$'\n<--target>\n<macos>' ]]
    [[ $output == *"# the app's lock"* ]]
    cmp Cargo.lock "$workspace/Cargo.lock"
    mv .nsh "generated-$command"
  done
}

@test "every nsh command replaces the previous workspace lockfile" {
  for command in "${commands[@]}"; do
    select_workspace "$command"
    mkdir -p "$workspace"
    echo "# locked to versions pnpm no longer vendors" > "$workspace/Cargo.lock"
    run_nsh "$command"
    [[ $output != *"no longer vendors"* ]]
    cmp Cargo.lock "$workspace/Cargo.lock"
  done
}

@test "every nsh command drops stale vendored crates and keeps generated manifests" {
  for command in "${commands[@]}"; do
    select_workspace "$command"
    mkdir -p "$workspace/.pnpm/crates"
    echo "# an old lockfile's crates" > "$workspace/.pnpm/crates/config.toml"
    echo "[workspace]" > "$workspace/Cargo.toml"
    run_nsh "$command" --target macos
    [[ ! -e "$workspace/.pnpm" && "$(cat "$workspace/Cargo.toml")" == "[workspace]" ]]
  done
}

@test "every nsh command lists licenses for its macOS runner" {
  for command in "${commands[@]}"; do
    select_workspace "$command"
    run_nsh "$command" --target macos
    [[ $output == "licenses of: $PWD/$workspace/rust-macos/Cargo.toml"$'\n'* ]]
  done
}

@test "nsh.sh propagates nsh's exit status" {
  run_nsh package
}
