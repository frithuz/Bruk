#!/usr/bin/env bash
# Runs the Native Shell CLI ($NSH_BIN, or nsh on PATH) on this repository, with the lockfile of the
# workspace it builds the app through started from Cargo.lock. Always build this checkout:
#
#   NSH_BIN=/path/to/nsh scripts/nsh.sh package --target macos
#
# nsh writes that workspace in .nsh/rust for the commands that build a development program for this
# Mac (run, dev and test), and in .nsh/rust-describe for the others, package among them.
#
# nsh starts Cargo from this repository, so Cargo takes every crate from the ones pnpm vendors for
# Cargo.lock; crates/factory-nsh-runners locks the extra crates nsh's workspace needs. A lockfile
# an earlier build left in the workspace can name versions Cargo.lock has since moved past, which
# pnpm no longer vendors, and Cargo doesn't move a locked version it can't find. Starting from
# Cargo.lock gives nsh's workspace the versions pnpm vendored.
#
# `pnpm install` takes nsh's workspace for a Cargo workspace too, and vendors the crates of the
# lockfile it finds there into its .pnpm. Cargo started inside the workspace, as cargo-about starts
# it, would take its crates from those, which Cargo.lock can have moved past. Without them it takes
# them from the ones pnpm vendors for this repository.
#
# nsh builds the macOS app through its Rust app's macOS runner, rust-macos in that workspace, so
# that's the crate whose dependencies factory-licenses lists, with their licenses, for the app to
# show (BRUK_LICENSES_APP_MANIFEST). Under Cargo, it lists factory-desktop's.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# Keep the default entry (.) and the identity we validated. Only run passes everything
# after -- to the app. For package, even after --, a positional argument selects another app.
check_args() {
  [[ $# -gt 0 ]] || { echo 'usage: nsh.sh <command> [options]' >&2; exit 2; }
  local command="$1"
  shift
  while (( $# )); do
    case "$1" in
      --) [[ "$command" == run ]] && return 0; break ;;
      --name|--name=*|--id|--id=*|--app-version|--app-version=*|--build|--build=*|--icon|--icon=*)
        break ;;
      --target|-o|--out|--sign|--arch|--profile|--installer-sign|--format|--device|--port|--host|\
      --points-per-cell|--window-size|--display|--extension|--filter|--junit|-j|--jobs|--browser|\
      --web-host|--tsc|--keystore|--key-alias|--keystore-password|--abi|--asset-url)
        [[ $# -ge 2 && ( "$2" != -* || "$2" == - ) ]] || break
        shift ;;
      --limits) if [[ "${2-}" == *=* && "$2" != -* ]]; then shift; fi ;;
      .|-?*) ;;
      *) break ;;
    esac
    shift
  done
  if (( $# )); then
    echo "error: expected Bruk's default entry and identity, unexpected argument '$1'" >&2
    exit 2
  fi
}
check_args "$@"
channel=dev
if [[ "${1-}" == package ]]; then
  channel="$(cat "$root/build-channel")"
fi
bash "$root/scripts/channel.sh" validate "$channel"
case "${1-}" in
  run | dev | test) workspace="$root/.nsh/rust" ;;
  *) workspace="$root/.nsh/rust-describe" ;;
esac
mkdir -p "$workspace"
cp "$root/Cargo.lock" "$workspace/Cargo.lock"
rm -rf "$workspace/.pnpm"
export BRUK_LICENSES_APP_MANIFEST="$workspace/rust-macos/Cargo.toml"
exec "${NSH_BIN:-nsh}" "$@"
