#!/usr/bin/env bash
# Runs the Native Shell CLI ($NSH_BIN, or nsh on PATH) on this repository, with the lockfile of the
# workspace it builds the app through, .nsh/rust/Cargo.lock, started from Cargo.lock. Takes what
# nsh takes:
#
#   NSH_BIN=/path/to/nsh scripts/nsh.sh package --target macos
#
# nsh starts Cargo from this repository, so Cargo takes every crate from the ones pnpm vendors for
# Cargo.lock; crates/factory-nsh-runners locks the extra crates nsh's workspace needs. A lockfile
# an earlier build left in .nsh/rust can name versions Cargo.lock has since moved past, which pnpm
# no longer vendors, and Cargo doesn't move a locked version it can't find. Starting from
# Cargo.lock gives nsh's workspace the versions pnpm vendored.
#
# nsh builds the macOS app through its Rust app's macOS runner, rust-macos in that workspace, so
# that's the crate whose dependencies factory-licenses lists, with their licenses, for the app to
# show (BRUK_LICENSES_APP_MANIFEST). Under Cargo, it lists factory-desktop's.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$root/.nsh/rust"
cp "$root/Cargo.lock" "$root/.nsh/rust/Cargo.lock"
export BRUK_LICENSES_APP_MANIFEST="$root/.nsh/rust/rust-macos/Cargo.toml"
exec "${NSH_BIN:-nsh}" "$@"
