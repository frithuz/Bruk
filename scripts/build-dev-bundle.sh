#!/usr/bin/env bash
# Internal staging step. The Rust packager owns the lock and publishes the signed bundle.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
scratch="${1:?expected the private staging folder}"
shift
bash scripts/channel.sh validate dev
name="$(node_modules/.bin/jq -r .dev.name channels.json)"
bundle="$scratch/$name.app"

# strip-macos-app.sh preserves metadata from this intermediate ad hoc signature.
bash scripts/nsh-cli.sh package --target macos --sign - --out "$scratch" "$@"
bash scripts/add-internet-access-policy.sh "$bundle"
bash scripts/strip-macos-app.sh "$bundle"
bash scripts/apply-macos-icon.sh "$bundle" "assets/${name// /}.icon"

# Only Dev packages the self-host peer. Match the actual app slices, including
# --arch universal, and copy the artifact Cargo selected for each one.
app="$(bash scripts/bundle.sh executable "$bundle")"
archs="$(lipo -archs "$app")"
peers=()
for arch in $archs; do
  case "$arch" in
    arm64) target=aarch64-apple-darwin ;;
    x86_64) target=x86_64-apple-darwin ;;
    *) echo "unsupported app architecture: $arch" >&2; exit 1 ;;
  esac
  peer="$(cargo build --locked --offline --release --target "$target" -p factory-fixture \
    --bin bruk-dev-fixture --message-format=json-render-diagnostics |
    node_modules/.bin/jq -ers '[.[] | select(.reason == "compiler-artifact" and .target.name == "bruk-dev-fixture" and .executable)
      | .executable] | select(length == 1) | .[0]')"
  [[ -f "$peer" && -x "$peer" && ! -L "$peer" ]] || exit 1
  peers+=("$peer")
done
mkdir "$bundle/Contents/Helpers"
helper="$bundle/Contents/Helpers/bruk-dev-fixture"
if [[ ${#peers[@]} == 1 ]]; then
  cp "${peers[0]}" "$helper"
else
  lipo -create "${peers[@]}" -output "$helper"
fi
xcrun strip -S "$helper"
bash scripts/sign-dev.sh "$bundle"
