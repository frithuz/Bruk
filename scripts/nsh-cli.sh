#!/usr/bin/env bash
# The Native Shell CLI the package scripts use: the one `pnpm install` links into node_modules/.bin
# from nsh's GitHub release, at the version package.json pins. The CLI packages the app with the nsh
# crates it's built with, so that version has to be the version of nsh-core in Cargo.lock.
#
#   bash scripts/nsh-cli.sh package --target macos   # run it through scripts/nsh.sh
#   bash scripts/nsh-cli.sh --check                  # only check the two versions (pnpm lint:nsh)
#
# Anything but --check goes to nsh, once package.json and Cargo.lock are checked to name the same
# version and the installed CLI to be it.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

version="$(awk -F'"' '$0 == "name = \"nsh-core\"" { found=1; next } found && /^version = "/ { print $2; found=0 }' "$root/Cargo.lock")"
if [[ -z "$version" ]]; then
  echo "error: Cargo.lock locks no nsh-core, so there's no nsh version to use." >&2
  exit 1
fi
if [[ "$version" == *$'\n'* ]]; then
  echo "error: Cargo.lock locks multiple copies of nsh-core. Move the workspace and factory-nsh-runners pins together as docs/building.md describes." >&2
  exit 1
fi

# The version after the last @ of devDependencies' "nsh": "gh-release:longbridge/nsh@<version>".
pinned="$(awk -F'"' '$2 == "nsh" && $4 ~ /^gh-release:longbridge\/nsh@/ { sub(/.*@/, "", $4); print $4; exit }' "$root/package.json")"
if [[ -z "$pinned" ]]; then
  echo "error: package.json has no \"nsh\": \"gh-release:longbridge/nsh@<version>\" devDependency to install nsh $version, the nsh-core version in Cargo.lock, from." >&2
  exit 1
fi
if [[ "$pinned" != "$version" ]]; then
  echo "error: package.json installs nsh $pinned, but Cargo.lock locks nsh-core $version. Move both to the same version, as docs/building.md says: the nsh devDependency in package.json and the nsh crates in Cargo.toml, then run \`pnpm install\`." >&2
  exit 1
fi

# Both the macOS runner and the app it embeds read this identity. Check before spawning
# either of them, including the unbundled development host.
case "${1-}" in
  --check | run | dev | test)
    python3 "$root/scripts/channel.py" validate dev
    [[ "$1" == --check ]] && exit 0
    ;;
  package) python3 "$root/scripts/channel.py" validate "$(cat "$root/build-channel")" ;;
esac

nsh="$root/node_modules/.bin/nsh"
if [[ ! -x "$nsh" ]]; then
  echo "error: nsh CLI not found at $nsh. Run \`pnpm install\`, which installs it." >&2
  exit 1
fi
installed="$("$nsh" --version 2>/dev/null)" || installed=""
installed="${installed%%$'\n'*}"
case "$installed" in
  "nsh $version" | "nsh $version "*) ;;
  *)
    echo "error: $nsh is ${installed:-of an unknown version}, not nsh $version, which package.json pins. Run \`pnpm install\`." >&2
    exit 1
    ;;
esac

NSH_BIN="$nsh" exec bash "$root/scripts/nsh.sh" "$@"
