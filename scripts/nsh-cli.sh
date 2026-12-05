#!/usr/bin/env bash
# The Native Shell CLI the package scripts use: the one in pnpm's global bin directory, built from
# the nsh-cli crate at the version of nsh-core in Cargo.lock, so the CLI that packages the app always
# matches the nsh crates the app is built with.
#
#   bash scripts/nsh-cli.sh install                  # build and install it (pnpm nsh:install)
#   bash scripts/nsh-cli.sh package --target macos   # run it through scripts/nsh.sh
#
# Anything but `install` goes to nsh, once the installed CLI is checked to be that version.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

version="$(awk -F'"' '$0 == "name = \"nsh-core\"" { found=1; next } found && /^version = "/ { print $2; exit }' "$root/Cargo.lock")"
if [[ -z "$version" ]]; then
  echo "error: Cargo.lock locks no nsh-core, so there's no nsh version to use." >&2
  exit 1
fi

# pnpm warns on stderr that --global skips its package manager check.
global_bin="$(pnpm bin -g 2>/dev/null)" || {
  echo "error: pnpm names no global bin directory for nsh; see \`pnpm bin -g\`." >&2
  exit 1
}
nsh="$global_bin/nsh"

if [[ "${1-}" == install ]]; then
  # pnpm builds the CLI outside this repository, where .cargo/config.toml doesn't turn off the
  # release profile's stripping, which Rust 1.100 can't do on macOS (see there).
  CARGO_PROFILE_RELEASE_STRIP=false pnpm add -g "crate:nsh-cli@$version"
  "$nsh" --version
  exit 0
fi

if [[ ! -x "$nsh" ]]; then
  echo "error: nsh CLI not found at $nsh. Run \`pnpm nsh:install\` first." >&2
  exit 1
fi
installed="$("$nsh" --version 2>/dev/null)" || installed=""
installed="${installed%%$'\n'*}"
case "$installed" in
  "nsh $version" | "nsh $version "*) ;;
  *)
    echo "error: $nsh is ${installed:-of an unknown version}, not nsh $version, the nsh-core version in Cargo.lock. Run \`pnpm nsh:install\`." >&2
    exit 1
    ;;
esac

NSH_BIN="$nsh" exec bash "$root/scripts/nsh.sh" "$@"
