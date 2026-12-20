#!/usr/bin/env bash
# Build into a private output directory. Publish just the checked Dev bundle to .nsh/out.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
open_app=false
if [[ "${1-}" == --open ]]; then
  open_app=true
  shift
fi
bash scripts/bundle.sh package-dev "$@"
name="$(node_modules/.bin/jq -r .dev.name channels.json)"
output=".nsh/out/$name.app"
echo "Packaged $output"
if [[ "$open_app" == true ]]; then
  unset NSH_APP_DIR
  open -n "$output"
fi
