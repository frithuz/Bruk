#!/usr/bin/env bash
set -euo pipefail

# Copies Bruk's Internet Access Policy, assets/InternetAccessPolicy.plist, into a packaged app
# bundle's Contents/Resources, where Little Snitch looks for it, and checks it with plutil when
# plutil is there. Run it before the bundle is signed: the packaging tasks run it before
# strip-macos-app.sh, which signs the bundle again ad hoc, and the release workflow before it signs
# the bundle with the Developer ID. Little Snitch only reads the policy of an app with an
# Apple-issued signature.
#
# Usage: add-internet-access-policy.sh <app bundle>

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_BUNDLE="${1:?expected an app bundle}"
POLICY="${INTERNET_ACCESS_POLICY:-$ROOT/assets/InternetAccessPolicy.plist}"
RESOURCES="$APP_BUNDLE/Contents/Resources"

if [ ! -f "$POLICY" ]; then
  echo "error: no Internet Access Policy at $POLICY" >&2
  exit 1
fi

if [ ! -d "$APP_BUNDLE/Contents" ]; then
  echo "error: app bundle not found at $APP_BUNDLE" >&2
  exit 1
fi

mkdir -p "$RESOURCES"
cp "$POLICY" "$RESOURCES/InternetAccessPolicy.plist"

if command -v plutil >/dev/null 2>&1; then
  plutil -lint "$RESOURCES/InternetAccessPolicy.plist" >/dev/null
fi

echo "Added the Internet Access Policy to $RESOURCES"
