#!/usr/bin/env bats

load nsh

setup() {
  setup_nsh_checkout
  pin_nsh 0.6.1
}

pin_nsh() {
  cat > package.json <<EOF
{
  "private": true,
  "scripts": {
    "dev:nsh": "bash scripts/nsh-cli.sh run --target macos"
  },
  "devDependencies": {
    "jq": "gh-release:jqlang/jq@jq-1.8.2",
    "nsh": "gh-release:longbridge/nsh@$1"
  }
}
EOF
}

run_cli() {
  run --separate-stderr bash scripts/nsh-cli.sh "$@"
  echo "$output"
  echo "$stderr"
  [[ ! -e fallback ]]
}

refuse_cli() {
  run_cli "$@"
  [[ $status == 1 && ! -e arguments && ! -e .nsh ]]
}

@test "nsh-cli runs the installed matching version through nsh.sh" {
  install_nsh "nsh 0.6.1 (abc1234)"
  run_cli package --target macos
  [[ $status == 0 && -f version-check ]]
  [[ "$(cat arguments)" == $'<package>\n<--target>\n<macos>' ]]
  cmp Cargo.lock .nsh/rust-describe/Cargo.lock
}

@test "nsh-cli refuses mismatched package.json and Cargo.lock" {
  pin_nsh 0.6.2
  install_nsh "nsh 0.6.1 (abc1234)"
  refuse_cli package
  [[ $stderr == *"package.json installs nsh 0.6.2, but Cargo.lock locks nsh-core 0.6.1"* ]]
  [[ $stderr == *"Move both to the same version"* && ! -e version-check ]]
}

@test "nsh-cli refuses even a prefix match of the installed version" {
  install_nsh "nsh 0.6.10 (abc1234)"
  refuse_cli package
  [[ $stderr == *"is nsh 0.6.10 (abc1234), not nsh 0.6.1"* && $stderr == *"pnpm install"* ]]
}

@test "nsh-cli requires a local installation even with nsh on PATH" {
  refuse_cli run
  [[ $stderr == *"nsh CLI not found"* && $stderr == *"node_modules/.bin/nsh"* && $stderr == *"pnpm install"* ]]
}

@test "nsh-cli --check validates pins without an installation or workspace" {
  run_cli --check
  [[ $status == 0 && -z $output && ! -e .nsh ]]
}

@test "nsh-cli run refuses a mismatched Dev checkout" {
  install_nsh "nsh 0.6.1"
  echo release > build-channel
  refuse_cli run
  [[ $stderr == *"expected dev"* ]]
}

@test "nsh-cli --check reports conflicting versions" {
  pin_nsh 0.7.0
  refuse_cli --check
  [[ $stderr == *"package.json installs nsh 0.7.0, but Cargo.lock locks nsh-core 0.6.1"* ]]
}

@test "nsh-cli refuses a missing package.json pin" {
  node_modules/.bin/jq 'del(.devDependencies.nsh)' package.json > missing
  mv missing package.json
  install_nsh "nsh 0.6.1 (abc1234)"
  refuse_cli package
  [[ $stderr == *"package.json has no"* && $stderr == *"nsh 0.6.1"* ]]
}

@test "nsh-cli --check rejects a second copy of nsh-core even when the first matches" {
  printf '\n[[package]]\nname = "nsh-core"\nversion = "0.7.0"\n' >> Cargo.lock
  refuse_cli --check
  [[ $stderr == *"multiple copies of nsh-core"* ]]
}

@test "nsh-cli refuses a Cargo.lock with no nsh-core" {
  printf 'version = 4\n\n[[package]]\nname = "nsh-cli"\nversion = "9.9.9"\n' > Cargo.lock
  install_nsh "nsh 9.9.9 (abc1234)"
  refuse_cli package
  [[ $stderr == *"locks no nsh-core"* ]]
}

@test "nsh-cli forwards profile arguments unchanged and returns the runner failure" {
  install_nsh "nsh 0.6.1"
  export FAKE_NSH_EXIT=24
  run_cli run --target macos -- --dev-profile "UI tests"
  [[ $status == 24 ]]
  [[ "$(cat arguments)" == $'<run>\n<--target>\n<macos>\n<-->\n<--dev-profile>\n<UI tests>' ]]
}
