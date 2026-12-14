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
# The window's content, in points, and how far down Finder centers each icon, both in the middle:
# Applications at the top as the light of the app icon, and Bruk.app below as its trunk. The
# background is drawn around this layout. Finder's path bar and status bar, if shown, cover the
# bottom 56 points, so Bruk.app's label and the caption stay above them.
WIDTH=480
HEIGHT=600
ICON_SIZE=128
APPLICATIONS_Y=128
APP_Y=410
CENTER_X=$((WIDTH / 2))

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/bruk-dmg.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT
stage="$TMP_DIR/stage"
mkdir -p "$stage" "$(dirname "$OUTPUT")"

ditto "$APP" "$stage/Bruk.app"
ln -s /Applications "$stage/Applications"
bash "$root/scripts/make-dmg-volume-icon.sh" "$root/assets/icon.png" "$stage/.VolumeIcon.icns"
bash "$root/scripts/make-dmg-background.sh" "$stage/.background.tiff" \
  "$WIDTH" "$HEIGHT" "$APPLICATIONS_Y" "$APP_Y"
xcrun SetFile -a V "$stage/.VolumeIcon.icns" "$stage/.background.tiff"

# Finder shows hidden files to those who ask for them, so those are placed below the content.
python3 "$root/scripts/make-dmg-layout.py" "$stage/.DS_Store" \
  --volume-name "$VOLUME_NAME" \
  --window "${WIDTH}x${HEIGHT}" \
  --icon-size "$ICON_SIZE" \
  --text-size 13 \
  --background .background.tiff \
  --icon Applications "$CENTER_X" "$APPLICATIONS_Y" \
  --icon Bruk.app "$CENTER_X" "$APP_Y" \
  --icon .background.tiff $((CENTER_X - 80)) $((HEIGHT + 160)) \
  --icon .VolumeIcon.icns $((CENTER_X + 80)) $((HEIGHT + 160))

# A raw image (UDTO) of a bare HFS+ volume, with no partition map, which the flag script can edit.
# hdiutil create is deprecated in favor of diskutil image create, and warns as much.
raw="$TMP_DIR/Bruk.cdr"
hdiutil create -quiet -srcfolder "$stage" -volname "$VOLUME_NAME" -fs HFS+ -layout NONE -format UDTO "$raw"
python3 "$root/scripts/set-dmg-volume-icon-flag.py" "$raw"

rm -f "$OUTPUT"
diskutil image create from --format UDZO "$raw" "$OUTPUT"
echo "Created $OUTPUT"
