#!/usr/bin/env bash
# Sign only the local channel's executable or bundle. Both paths use the same Keychain identity.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$root/scripts/channel.sh" validate dev
if [[ -d "$1" ]]; then
  bash "$root/scripts/bundle.sh" verify-unsigned dev "$1" >/dev/null
else
  bash "$root/scripts/bundle.sh" verify-image dev "$1"
fi
identifier="$("$root/node_modules/.bin/jq" -r .dev.id "$root/channels.json")"
identity="${BRUK_DEV_SIGN_IDENTITY:-}"
if [[ -z "$identity" ]] && security find-identity -v -p codesigning 2>/dev/null | grep -Fq '"Bruk Local Dev"'; then
  identity="Bruk Local Dev"
fi
if [[ -z "$identity" ]]; then
  echo 'note: signing Bruk Dev ad hoc. Run pnpm -C scripts macos:setup-dev-cert for a stable local signature.' >&2
  identity=-
fi
if [[ -d "$1" ]]; then
  codesign --force --sign "$identity" --identifier "$identifier.fixture" --timestamp=none \
    "$1/Contents/Helpers/bruk-dev-fixture"
fi
codesign --force --sign "$identity" --identifier "$identifier" --timestamp=none "$1"
