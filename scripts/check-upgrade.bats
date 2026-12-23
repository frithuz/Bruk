#!/usr/bin/env bats
# Runs crates/factory-desktop/tests/upgrade.rs against a Release build. Only Release updates
# itself, and nothing but the release job may promote a checkout to it, so this builds a copy.
# The copy stays in target/ to keep the next run incremental. It never opens Bruk's window.
#
#   pnpm exec bats scripts/check-upgrade.bats
setup() {
  if [[ "$(uname -s)" != Darwin ]]; then skip "Bruk updates itself on macOS only"; fi
  root="$(cd "$BATS_TEST_DIRNAME/.." && pwd -P)"
  work="$root/target/upgrade-checkout"
  mkdir -p "$work"
  cd "$root"
  # Keeps modification times, so Cargo only rebuilds what changed.
  rsync -a --delete --exclude=target --exclude=.pnpm --exclude=node_modules --exclude=/build-channel \
    Cargo.toml Cargo.lock rust-toolchain.toml deny.toml nsh.json channels.json \
    .cargo assets crates examples man protocol scripts "$work/"
  ln -sfn "$root/.pnpm" "$work/.pnpm"
  ln -sfn "$root/node_modules" "$work/node_modules"
  cd "$work"
  if [[ "$(cat build-channel 2>/dev/null)" != release ]]; then echo release > build-channel; fi
  unset CARGO_BUILD_BUILD_DIR
  export CARGO_TARGET_DIR="$work/target" CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true
  export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=none CARGO_TERM_COLOR=never
}

@test "Bruk upgrade updates a closed Release app and explains every refusal" {
  local expected
  expected="$(grep -c '^#\[test\]$' crates/factory-desktop/tests/upgrade.rs)"
  run cargo test --frozen -p factory-desktop --test upgrade -- --ignored --test-threads=2
  echo "$output"
  # libtest succeeds even when it ran nothing.
  [[ "$status" == 0 && "$output" == *"test result: ok. $expected passed; 0 failed; 0 ignored;"* ]]
}
