#!/usr/bin/env bash
# Internal staging step. The Rust packager owns the lock and publishes the signed bundle.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
scratch="${1:?expected the private staging folder}"
shift
bash scripts/channel.sh validate dev
name="$(node_modules/.bin/jq -r .dev.name channels.json)"
bundle="$scratch/$name.app"

# strip-macos-app.sh preserves metadata from this intermediate ad hoc signature.
bash scripts/nsh-cli.sh package --target macos --sign - --out "$scratch" "$@"
bash scripts/add-internet-access-policy.sh "$bundle"
bash scripts/strip-macos-app.sh "$bundle"
bash scripts/apply-macos-icon.sh "$bundle" "assets/${name// /}.icon"
bash scripts/sign-dev.sh "$bundle"
