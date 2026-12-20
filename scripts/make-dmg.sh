#!/usr/bin/env bash
set -euo pipefail

# Builds Bruk's disk image from Bruk.app: the app, a link to /Applications, the volume icon, and
# the background and .DS_Store that lay out its Finder window. The image is compressed and
# read-only; sign it afterwards.
#
# It mounts nothing, as the release runner can't attach an image: hdiutil attach fails there with
# "Device not configured". hdiutil create -srcfolder works there, and copies the .DS_Store that
# diskutil image create from leaves out, but not the staging folder's custom icon flag, so the
# flag is set in the raw image before diskutil compresses it.
#
# Usage: make-dmg.sh <Bruk.app> <output.dmg>

usage="usage: make-dmg.sh <Bruk.app> <output.dmg>"
APP="${1:?$usage}"
OUTPUT="${2:?$usage}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [ ! -d "$APP" ]; then
  echo "error: app bundle not found at $APP" >&2
  exit 1
fi

VOLUME_NAME="Bruk"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/bruk-dmg.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT
stage="$TMP_DIR/stage"
mkdir -p "$stage" "$(dirname "$OUTPUT")"

ditto "$APP" "$stage/$VOLUME_NAME.app"
ln -s /Applications "$stage/Applications"
swiftc -module-cache-path "$TMP_DIR/swift-module-cache" "$root/scripts/dmg.swift" -o "$TMP_DIR/dmg"
"$TMP_DIR/dmg" stage "$stage" "$VOLUME_NAME" "$root/assets/icon.png"
xcrun SetFile -a V "$stage/.VolumeIcon.icns" "$stage/.background.tiff"

# A raw image (UDTO) of a bare HFS+ volume, with no partition map, which the flag script can edit.
# hdiutil create is deprecated in favor of diskutil image create, and warns as much.
raw="$TMP_DIR/Bruk.cdr"
hdiutil create -quiet -srcfolder "$stage" -volname "$VOLUME_NAME" -fs HFS+ -layout NONE -format UDTO "$raw"
python3 "$root/scripts/set-dmg-volume-icon-flag.py" "$raw"

rm -f "$OUTPUT"
diskutil image create from --format UDZO "$raw" "$OUTPUT"
echo "Created $OUTPUT"
