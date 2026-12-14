#!/usr/bin/env bash
# Both pnpm dev and pnpm dev:profile build the same app. Keep the profile name in argv,
# never in the environment that a workflow or another Bruk launch could inherit.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
python3 scripts/channel.py validate dev
if [[ "${1-}" == --dev-profile && -z "${2-}" ]]; then
  echo 'usage: pnpm dev:profile <name>' >&2
  exit 2
fi

# The optional unreleased features do not select an app identity.
BRUK_FEATURES="${BRUK_FEATURES-unreleased}"
if [[ -n "$BRUK_FEATURES" ]]; then
  cargo build -p factory-desktop --features "$BRUK_FEATURES"
else
  cargo build -p factory-desktop
fi

bin="${CARGO_TARGET_DIR:-target}/debug/factory-desktop"
python3 scripts/channel.py verify-image dev "$bin"
bash scripts/sign-dev.sh "$bin"
exec "$bin" "$@"
