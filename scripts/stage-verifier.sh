#!/usr/bin/env bash
# RELEASE_TAG=v… pnpm pipeline verifier --full --no-cache --offline --ignore-scripts
# On macOS, run after notarizing the app and before cleaning up signing materials.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
  echo "error: $*" >&2
  exit 1
}

prepare_macos() {
  # Use the same temporary keychain, notary key and Developer ID requirement
  # as the app. The signing step exports its team in CODE_REQUIREMENT.
  : "${RUNNER_TEMP:?}" "${SIGNING_IDENTITY:?}" "${CODE_REQUIREMENT:?}" "${API_KEY_ID:?}" "${API_ISSUER_ID:?}"
  keychain="$RUNNER_TEMP/signing.keychain-db"
  key="$RUNNER_TEMP/AuthKey.p8"
  [[ "$SIGNING_IDENTITY" != - && -s "$keychain" && -s "$key" ]] || fail "missing release signing materials"
  identifier="$(jq -er '.release.id | select(test("^[a-zA-Z0-9.-]+$")) + ".verify"' channels.json)"
  requirement="identifier \"$identifier\" and ($CODE_REQUIREMENT)"
}

sign_macos() {
  [[ "$(lipo -archs "$binary")" == arm64 ]] || fail "expected an arm64-only verifier"
  # No app frameworks, libraries from the checkout or external runtimes.
  otool -L "$binary" | awk 'NR > 1 && $1 !~ /^\/usr\/lib\// {bad=1} END {exit bad || NR < 2}' ||
    fail "unexpected verifier dependencies"
  # The workspace defers macOS stripping to Xcode (.cargo/config.toml).
  xcrun strip -S "$binary"
  codesign --force --options runtime --timestamp --identifier "$identifier" \
    --sign "$SIGNING_IDENTITY" --keychain "$keychain" "$binary"
  codesign --verify --strict --verbose=2 -R="$requirement" "$binary"
}

notarize_macos() {
  # A standalone Mach-O cannot be stapled. Submit a temporary ZIP, then
  # check the ticket for the raw executable that will actually ship.
  local archive="$work/notary.zip" response="$work/response.json"
  (cd "$work" && zip -Xq "$archive" "$name")
  xcrun notarytool submit "$archive" --key "$key" --key-id "$API_KEY_ID" --issuer "$API_ISSUER_ID" \
    --wait --timeout 20m --output-format json >"$response"
  jq -e -s 'length == 1 and (.[0] | .status == "Accepted" and (.id | type == "string" and length > 0))' \
    "$response" >/dev/null || fail "verifier notarization was not accepted"
  codesign --verify --strict --verbose=2 --check-notarization -R="$requirement and notarized" "$binary"
}

check_linux() {
  # Use the native GNU toolchain. Check the ELF header independently of
  # uname, and allow only system runtime libraries, with no build paths.
  strip --strip-debug "$binary"
  LC_ALL=C readelf -Whld "$binary" | awk -v machine="$machine" -v loader="$loader" '
    $1 == "Class:" { elf64 = $2 == "ELF64" }
    $1 == "Machine:" {
      sub(/^[[:space:]]*Machine:[[:space:]]*/, "")
      native = $0 == machine
    }
    /\[Requesting program interpreter:/ {
      sub(/^[[:space:]]*/, "")
      if ($0 != "[Requesting program interpreter: " loader "]") bad = 1
      interpreters++
    }
    /\((RPATH|RUNPATH)\)/ { bad = 1 }
    /\(NEEDED\)/ && $NF !~ /^\[(lib(c|gcc_s|m|pthread|dl|rt)|ld-linux-(aarch64|x86-64))\.so\.[0-9]+\]$/ { bad = 1 }
    END { exit !elf64 || !native || interpreters != 1 || bad }
  ' || fail "unexpected verifier architecture or dependencies for $platform"
}

[[ "${RELEASE_TAG:-}" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || fail "invalid release tag"
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64)
    platform=macos-arm64
    target=aarch64-apple-darwin
    checksum=(shasum -a 256)
    prepare_macos
    ;;
  Linux-x86_64)
    platform=linux-x86_64
    target=x86_64-unknown-linux-gnu
    machine="Advanced Micro Devices X86-64"
    loader=/lib64/ld-linux-x86-64.so.2
    checksum=(sha256sum)
    ;;
  Linux-aarch64|Linux-arm64)
    platform=linux-arm64
    target=aarch64-unknown-linux-gnu
    machine=AArch64
    loader=/lib/ld-linux-aarch64.so.1
    checksum=(sha256sum)
    ;;
  *) fail "unsupported verifier build host" ;;
esac

name="bruk-verify-$RELEASE_TAG-$platform"
dist="${VERIFIER_DIST:-dist}"
mkdir -p "$dist"
dist="$(cd "$dist" && pwd -P)"
for file in "$dist/$name" "$dist/$name.sha256"; do
  [[ ! -e "$file" && ! -L "$file" ]] || fail "refusing to replace $file"
done
work="$(mktemp -d "$dist/.verifier.XXXXXXXX")"
trap 'rm -r "$work"' EXIT
binary="$work/$name"

# Ask Cargo for the artifact path, including with a custom target directory.
artifact="$(cargo build --locked --offline --release --target "$target" -p factory-verify \
  --bin bruk-verify --message-format=json-render-diagnostics |
  jq -ers '[.[] | select(.reason == "compiler-artifact" and .target.name == "bruk-verify" and .executable)
    | .executable] | select(length == 1) | .[0]')"
[[ -f "$artifact" && -x "$artifact" && ! -L "$artifact" ]] || fail "missing verifier executable"
cp "$artifact" "$binary"
case "$platform" in
  macos-*) sign_macos ;;
  linux-*) check_linux ;;
esac
expected="$(cd "$work" && "${checksum[@]}" "$name")"
if [[ "$platform" == macos-* ]]; then notarize_macos; fi
BRUK_VERIFY_BIN="$binary" bash scripts/nextest.sh --profile ci --locked --offline -p factory-verify --test command --test-threads 1

# Checksum the exact bytes that passed the checks. Keep the ZIP,
# diagnostic files and incomplete results out of the release assets.
(
  cd "$work"
  "${checksum[@]}" "$name" > "$name.sha256"
  [[ "$(cat "$name.sha256")" == "$expected" ]] || fail "verifier changed during checks"
  "${checksum[@]}" -c "$name.sha256"
)
# A second run may have staged files while notarization was pending. Link
# into the parent by basename so even a new directory with that name fails.
ln "$binary" "$dist/"
if ! ln "$binary.sha256" "$dist/"; then
  if [[ ! -L "$dist/$name" && "$binary" -ef "$dist/$name" ]]; then
    rm "$dist/$name"
  fi
  fail "could not stage $name.sha256"
fi
printf '%s\n' "$expected"
