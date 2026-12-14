#!/usr/bin/env bash
# A non-publishing, ad hoc signed Release build beside an existing local Dev build.
# Only the disposable source copy below receives a version, a Release identity and a test key.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$root"
dev=".nsh/out/$(jq -r .dev.name channels.json).app"
dev_exe="$(python3 scripts/channel.py verify dev "$dev")"
python3 scripts/check-channel-startup.py "$dev_exe" dev "$(jq -r .version nsh.json)"

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
source_copy="$scratch/Release fixture"
mkdir "$source_copy"
cp -R Cargo.lock Cargo.toml .cargo rust-toolchain.toml package.json nsh.json build-channel channels.json \
  assets crates man scripts "$source_copy/"
ln -s "$root/node_modules" "$source_copy/node_modules"
ln -s "$root/.pnpm" "$source_copy/.pnpm"
cd "$source_copy"

# Identity and optimization are independent. For this smoke test, avoid another full LTO.
unset CARGO_TARGET_DIR
export CARGO_NET_OFFLINE=true CARGO_PROFILE_RUNNER_LTO=off
export CARGO_PROFILE_RUNNER_OPT_LEVEL=0 CARGO_PROFILE_RUNNER_CODEGEN_UNITS=16
version=0.2.1-rc.1
bash scripts/stamp-version.sh "$version"
UPDATER_PUBLIC_KEY='iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w=' python3 scripts/channel.py stamp-release
bash scripts/nsh-cli.sh package --target macos
bundle=".nsh/out/Bruk.app"
bash scripts/add-internet-access-policy.sh "$bundle"
bash scripts/strip-macos-app.sh "$bundle"
bash scripts/apply-macos-icon.sh "$bundle" "assets/Bruk.icon"
codesign --force --sign - --timestamp=none --identifier "$(jq -r .release.id channels.json)" "$bundle"
apps="$scratch/Applications"
release_copy="$apps/Bruk.app"
dev_copy="$apps/${dev##*/}"
mkdir -p "$apps" "$scratch/home"
ditto "$bundle" "$release_copy"
ditto "$root/$dev" "$dev_copy"
exe="$(python3 scripts/channel.py verify release "$release_copy")"
python3 scripts/check-channel-startup.py "$exe" release "$version"
shasum -a 256 "$exe" > "$scratch/release.sha256"
HOME="$scratch/home" CFFIXED_USER_HOME="$scratch/home" \
  xcrun swift scripts/tests/check-app-icons.swift "$release_copy" "$dev_copy"
dev_exe="$(python3 "$root/scripts/channel.py" verify dev "$dev_copy")"
python3 scripts/check-channel-startup.py "$dev_exe" dev "$(jq -r .version "$root/nsh.json")"
mv "$dev_copy" "$scratch/Renamed.app"
python3 "$root/scripts/channel.py" verify dev "$scratch/Renamed.app" >/dev/null
rm -rf "$scratch/Renamed.app"
shasum -a 256 -c "$scratch/release.sha256"
python3 scripts/channel.py verify release "$release_copy" >/dev/null

# The original checkout, Dev executable and signing identity must still agree.
cd "$root"
python3 scripts/channel.py verify dev "$dev" >/dev/null
