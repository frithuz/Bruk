#!/usr/bin/env bash
# Build into a private output directory. Publish just the checked Dev bundle to .nsh/out.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
open_app=false
if [[ "${1-}" == --open ]]; then
  open_app=true
  shift
fi
for arg in "$@"; do
  case "$arg" in
    -v|--verbose|--arch|--arch=*|arm64|x86_64|universal) ;;
    *) echo 'usage: pnpm package [--verbose] [--arch <arch>]' >&2; exit 2 ;;
  esac
done
bash scripts/channel.sh validate dev
inputs="$(python3 scripts/self-host.py inputs)"
name="$(node_modules/.bin/jq -r .dev.name channels.json)"
mkdir -p .nsh/out
scratch="$(mktemp -d .nsh/out/.package-XXXXXXXX)"
trap 'rm -rf "$scratch"' EXIT
bundle="$scratch/$name.app"
output=".nsh/out/$name.app"

# strip-macos-app.sh preserves metadata from this intermediate ad hoc signature.
bash scripts/nsh-cli.sh package --target macos --sign - --out "$scratch" "$@"
bash scripts/add-internet-access-policy.sh "$bundle"
bash scripts/strip-macos-app.sh "$bundle"
bash scripts/apply-macos-icon.sh "$bundle" "assets/${name// /}.icon"
bash scripts/sign-dev.sh "$bundle"
python3 scripts/channel.py verify dev "$bundle" >/dev/null

# Don't replace a Release app even if someone renamed it to the Dev bundle's name.
if [[ -e "$output" || -L "$output" ]]; then
  if [[ -L "$output" || "$(plutil -extract CFBundleIdentifier raw "$output/Contents/Info.plist")" != "$(node_modules/.bin/jq -r .dev.id channels.json)" ]]; then
    echo "error: move the unrelated bundle at $output before rebuilding." >&2
    exit 1
  fi
  mv "$output" "$scratch/previous.app"
fi
if ! mv "$bundle" "$output"; then
  if [[ -d "$scratch/previous.app" ]]; then
    mv "$scratch/previous.app" "$output"
  fi
  exit 1
fi
python3 scripts/self-host.py receipt "$inputs"
echo "Packaged $output"
if [[ "$open_app" == true ]]; then
  unset NSH_APP_DIR
  open -n "$output"
fi
