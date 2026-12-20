#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
bash scripts/channel.sh validate dev

# The optional unreleased features do not select an app identity.
BRUK_FEATURES="${BRUK_FEATURES-unreleased}"
if [[ -n "$BRUK_FEATURES" ]]; then
  cargo build -p factory-desktop --features "$BRUK_FEATURES"
else
  cargo build -p factory-desktop
fi

exec bash scripts/sign-dev.sh "${CARGO_TARGET_DIR:-target}/debug/factory-desktop"
