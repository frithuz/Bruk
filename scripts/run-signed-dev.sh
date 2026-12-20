#!/usr/bin/env bash
# Both pnpm dev and pnpm dev:profile build the same app. Keep the profile name in argv,
# never in the environment that a workflow or another Bruk launch could inherit.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
bash scripts/channel.sh validate dev
if [[ "${1-}" == --dev-profile && -z "${2-}" ]]; then
  echo 'usage: pnpm dev:profile <name>' >&2
  exit 2
fi

# Only the build and signature need the shared Cargo slot.
pnpm --silent -C scripts build:signed-dev
exec "${CARGO_TARGET_DIR:-target}/debug/factory-desktop" "$@"
