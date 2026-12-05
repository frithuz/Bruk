#!/usr/bin/env bash
set -euo pipefail

# Strips the debug info from a packaged Bruk.app's executable before it's signed for release. That
# breaks the ad hoc signature `nsh package` gave the bundle, so the script signs it again ad hoc,
# keeping that signature's identifier, entitlements, requirements and flags. Then it checks that the
# executable has no debug map entries left: the OSO stabs `nm -ap` lists, which name object files
# under the build machine's target folder.
#
# Cargo's release profile strips debug info itself, which rustc does on macOS with the toolchain's
# rust-objcopy. Rust 1.100's can't load libLLVM.dylib (rust-lang/rust#164063, fixed in Rust 1.101.0),
# so .cargo/config.toml turns that off, and the packaging tasks and the release workflow strip here
# with Xcode's strip instead.
#
# Usage: strip-macos-app.sh [<app bundle>]

APP_BUNDLE="${1:-.nsh/out/Bruk.app}"
EXECUTABLE="$APP_BUNDLE/Contents/MacOS/$(basename "$APP_BUNDLE" .app)"

if [ ! -d "$APP_BUNDLE" ]; then
  echo "error: app bundle not found at $APP_BUNDLE" >&2
  exit 1
fi

if [ ! -f "$EXECUTABLE" ] || [ ! -x "$EXECUTABLE" ]; then
  echo "error: no executable at $EXECUTABLE" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# nm prints each stab's type, such as OSO, as the fifth field of its line.
debug_map_entries() {
  xcrun nm -ap "$1" | awk '$5 == "OSO" { n++ } END { print n + 0 }'
}

before="$(debug_map_entries "$EXECUTABLE")"

# strip warns that it invalidates the executable's signature, which is signed again below.
if ! xcrun strip -S "$EXECUTABLE" 2>"$TMP_DIR/strip.err"; then
  cat "$TMP_DIR/strip.err" >&2
  echo "error: couldn't strip the debug info from $EXECUTABLE" >&2
  exit 1
fi
grep -v "will invalidate the code signature" "$TMP_DIR/strip.err" >&2 || true

after="$(debug_map_entries "$EXECUTABLE")"
if [ "$after" -ne 0 ]; then
  echo "error: $EXECUTABLE still has $after debug map entries (OSO stabs) after stripping" >&2
  exit 1
fi

# The release workflow signs the bundle with the Developer ID afterwards; apply-macos-icon.sh signs
# it again too when it adds the icon.
codesign --force --sign - \
  --preserve-metadata=identifier,entitlements,requirements,flags,runtime \
  --timestamp=none \
  "$APP_BUNDLE"

echo "Stripped the debug info from $EXECUTABLE ($before debug map entries before, none after) and signed $APP_BUNDLE again ad hoc"
