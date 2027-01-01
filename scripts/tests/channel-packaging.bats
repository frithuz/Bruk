#!/usr/bin/env bats
# Run the checkout's wrappers in a private checkout with a sibling Applications
# folder. Only the desktop build, Native Shell and macOS tools are substitutes.
load nsh

setup_file() {
  cd "$BATS_TEST_DIRNAME/../.."
  set -o pipefail
  CARGO_BUILD_JOBS=3 cargo build --offline --locked -p factory-bundle --message-format=json |
    jq -er 'select(.target.name == "factory-bundle" and .executable) | .executable' > "$BATS_FILE_TMPDIR/verifier"
}

setup() {
  local pnpm_bin
  pnpm_bin="$(command -v pnpm)"
  setup_nsh_checkout
  root="$BATS_TEST_DIRNAME/../.."
  export VERIFIER="$(cat "$BATS_FILE_TMPDIR/verifier")"
  [[ -x $VERIFIER ]]
  cp "$root"/{package.json,Cargo.toml,Cargo.lock,rust-toolchain.toml,pnpm-lock.yaml,pnpm-workspace.yaml} .
  mkdir -p .cargo crates man protocol examples
  cp "$root"/.cargo/{config,frithuz}.toml .cargo/
  cp "$root"/scripts/{strip-macos-app,apply-macos-icon,add-internet-access-policy,run-signed-dev,sign-dev,bundle,build-dev-bundle,package-app}.sh scripts/
  cp "$root"/scripts/{package.json,build-signed-dev.sh} scripts/
  ln -s "$pnpm_bin" tools/pnpm
  mkdir -p assets/BrukDev.icon
  cp "$root/assets/InternetAccessPolicy.plist" assets/
  ln -s "$root/node_modules/.bin/jq" tools/jq

  export CALLS="$PWD/calls" CARGO_TARGET_DIR=target
  export SIGNED_ID=dev.frithuz.bruk.dev BRUK_DEV_SIGN_IDENTITY=-
  unset INTERNET_ACCESS_POLICY
  cat > tools/cargo <<'SH'
#!/bin/bash
case "$1" in
  build)
    echo "cargo $*" >> "$CALLS"
    if [[ "$*" == *" -p factory-fixture --bin bruk-dev-fixture "* ]]; then
      [[ "$2 $3 $4 $5" == "--locked --offline --release --target" ]] || exit 1
      printf '%s\n' "$6" > "target peer $6"
      chmod +x "target peer $6"
      jq -nc --arg exe "$PWD/target peer $6" '{reason:"compiler-artifact",target:{name:"bruk-dev-fixture"},executable:$exe}'
    fi ;;
  run)
    [[ "$1 $2 $3 $4 $5 $6 $7" == "run --quiet --offline --locked -p factory-bundle --" ]] || exit 9
    shift 7
    exec "$VERIFIER" "$@" ;;
  *) exit 9 ;;
esac
SH
  cat > node_modules/.bin/nsh <<'SH'
#!/bin/bash
set -eu
if [[ $1 == --version ]]; then
  jq -r '"nsh " + (.devDependencies.nsh | split("@") | last)' package.json
  exit
fi
[[ "$1 $2 $3 $4 $5 $6" == "package --target macos --sign - --out" ]]
cp -R "$BUNDLE" "$7/"
if [[ -n ${EDIT_INPUT:-} ]]; then echo changed > "$EDIT_INPUT"; fi
SH
  cat > tools/codesign <<'SH'
#!/bin/bash
echo "codesign $*" >> "$CALLS"
if [[ $1 == --display ]]; then
  case "$3" in
    */Helpers/bruk-dev-fixture) echo "Identifier=$SIGNED_ID.fixture" >&2 ;;
    *) echo "Identifier=$SIGNED_ID" >&2 ;;
  esac
fi
SH
  cat > tools/lipo <<'SH'
#!/bin/bash
case $1 in
  -archs) echo "${SLICES:-arm64}" ;;
  -create)
    [[ "$4" == -output ]] || exit 1
    cat "$2" "$3" > "$5"
    chmod +x "$5" ;;
  *) exit 1 ;;
esac
SH
  cat > tools/xcrun <<'SH'
#!/bin/bash
case "$1 $2" in
  "--find actool") exit 1 ;;
  "nm -ap"|"strip -S") exit 0 ;;
  *) exit 9 ;;
esac
SH
  cat > tools/open <<'SH'
#!/bin/bash
[[ $# == 2 ]] || exit 2
echo "open $*" >> "$CALLS"
SH
  chmod +x tools/{cargo,codesign,xcrun,lipo,open} node_modules/.bin/nsh
}

make_bundle() {
  [[ -x /usr/bin/plutil ]] || skip "the unsigned bundle verifier needs Apple's plutil"
  export BUNDLE="$BATS_TEST_TMPDIR/Applications/$(jq -r .name nsh.json).app"
  local contents="$BUNDLE/Contents"
  local nsh="$contents/Resources/nsh"
  mkdir -p "$nsh/assets" "$contents/MacOS"
  jq '{
    CFBundleExecutable: "App With Spaces", CFBundleIconFile: "AppIcon",
    CFBundleDisplayName: .name, CFBundleName: .name, CFBundleIdentifier: .id,
    CFBundleShortVersionString: .version, CFBundleVersion: (.build | tostring)
  }' nsh.json > info.json
  /usr/bin/plutil -convert xml1 -o "$contents/Info.plist" info.json
  jq -r .icon nsh.json > "$contents/Resources/AppIcon.icns"
  jq '{name,id,version,window}' nsh.json > "$nsh/app.json"
  if [[ $1 == release ]]; then
    jq '{name,id,version,build} + .updater' nsh.json > "$nsh/assets/nsh-updater.json"
  fi
  echo "BRUK-CHANNEL:$1!" > "$contents/MacOS/App With Spaces"
  chmod +x "$contents/MacOS/App With Spaces"
}

@test "only stamping switches signed bundles, icon, updater and window policy to Release" {
  export BRUK_CHANNEL=release UPDATER_PUBLIC_KEY=test GITHUB_ACTIONS=true
  export GITHUB_WORKSPACE="$PWD" RELEASE_VERSION=0.2.1-rc.2
  jq -e 'has("updater") == false and .window.restoreBounds == false and .icon == "assets/icon-dev.png"' nsh.json
  run cmp "$root/assets/icon-dev.png" "$root/assets/icon.png"
  [[ $status == 1 ]]
  jq --arg version "$RELEASE_VERSION" '.version = $version' nsh.json > stamped
  mv stamped nsh.json
  bash scripts/channel.sh validate dev
  make_bundle dev
  local dev=$BUNDLE
  [[ $dev == */"Bruk Dev.app" ]]
  mkdir "$dev/Contents/Helpers"
  cp "$dev/Contents/MacOS/App With Spaces" "$dev/Contents/Helpers/bruk-dev-fixture"
  bash scripts/bundle.sh verify dev "$dev"
  bash scripts/channel.sh stamp-release
  run bash scripts/channel.sh validate dev
  [[ $status == 1 ]]
  bash scripts/channel.sh validate release
  jq -e '.updater == {github:"frithuz/Bruk",publicKey:"test"} and .window.restoreBounds and .icon == "assets/icon.png"' nsh.json
  run bash scripts/package-app.sh
  [[ $status == 1 && $output == *"expected dev"* && ! -e .nsh/out ]]
  make_bundle release
  [[ $BUNDLE == */Bruk.app ]]
  export SIGNED_ID=dev.frithuz.bruk
  bash scripts/bundle.sh verify release "$BUNDLE"
  cp -R "$dev/Contents/Helpers" "$BUNDLE/Contents/"
  run bash scripts/bundle.sh verify release "$BUNDLE"
  [[ $status == 1 && "$output" == *"unexpected Dev fixture in Release"* ]]
  rm "$BUNDLE/Contents/Helpers/bruk-dev-fixture"
  run bash scripts/bundle.sh verify release "$dev"
  [[ $status == 1 ]]
  rm "$BUNDLE/Contents/Resources/nsh/assets/nsh-updater.json"
  run bash scripts/bundle.sh verify release "$BUNDLE"
  [[ $status == 1 ]]
}

@test "packaging and reopening Dev without actool preserve the Release output" {
  make_bundle dev
  mkdir -p .nsh/out/Bruk.app
  echo release > .nsh/out/Bruk.app/keep
  run bash scripts/package-app.sh
  [[ $status == 0 && $output == *"keeping AppIcon.icns"* ]]
  local helper=".nsh/out/Bruk Dev.app/Contents/Helpers/bruk-dev-fixture"
  [[ -x "$helper" && "$(cat "$helper")" == aarch64-apple-darwin ]]
  grep -F -- '--sign - --identifier dev.frithuz.bruk.dev.fixture ' calls
  local receipt=.nsh/out/self-host.json
  jq -e --arg expected "$(bash scripts/bundle.sh inputs)" '.sources == $expected and (.bundle | length == 64)' "$receipt"
  echo changed > crates/input
  export BRUK_DEV_SIGN_IDENTITY="Bruk Local Dev"
  bash scripts/package-app.sh --open
  run bash scripts/package-app.sh --name Bruk
  [[ $status == 2 ]]
  [[ "$(cat .nsh/out/Bruk.app/keep)" == release ]]
  grep -F -- '--sign - --identifier dev.frithuz.bruk.dev ' calls
  grep -F -- '--sign Bruk Local Dev --identifier dev.frithuz.bruk.dev ' calls
  grep -F -- '--sign Bruk Local Dev --identifier dev.frithuz.bruk.dev.fixture ' calls
  grep -Fx 'open -n .nsh/out/Bruk Dev.app' calls
  jq -e --arg expected "$(bash scripts/bundle.sh inputs)" '.sources == $expected' "$receipt"
  [[ "$(cat calls)" != *"--identifier dev.frithuz.bruk "* ]]
}

@test "the packaged fixture matches both slices of a universal Dev bundle" {
  make_bundle dev
  export SLICES='x86_64 arm64'
  bash scripts/package-app.sh --arch universal
  local helper=".nsh/out/Bruk Dev.app/Contents/Helpers/bruk-dev-fixture"
  [[ -x "$helper" && "$(cat "$helper")" == $'x86_64-apple-darwin\naarch64-apple-darwin' ]]
  export SLICES=unknown
  run bash scripts/package-app.sh --arch universal
  [[ $status == 1 && $output == *"unsupported app architecture"* ]]
  [[ ! -e .nsh/out/self-host.json ]]
}

@test "a direct rebuild invalidates the old receipt when inputs change during packaging" {
  make_bundle dev
  bash scripts/package-app.sh --arch arm64 -v
  [[ -f .nsh/out/self-host.json ]]
  export EDIT_INPUT=crates/fixture
  run bash scripts/package-app.sh --open
  [[ $status == 1 && $output == *"sources changed during packaging"* ]]
  [[ ! -e .nsh/out/self-host.json && "$(cat calls)" != *"open -n"* ]]
}

@test "packaging leaves a renamed Release bundle or a link in the Dev output untouched" {
  make_bundle dev
  local dev=".nsh/out/Bruk Dev.app"
  local release=".nsh/out/Bruk.app"
  mkdir -p "$dev/Contents"
  jq '.CFBundleIdentifier = "dev.frithuz.bruk"' info.json > "$dev/Contents/Info.plist"
  echo release > "$dev/keep"
  run bash scripts/package-app.sh
  [[ $status == 1 && $output == *"move the unrelated bundle"* && "$(cat "$dev/keep")" == release ]]
  mv "$dev" "$release"
  ln -s Bruk.app "$dev"
  run bash scripts/package-app.sh
  [[ $status == 1 && $output == *"move the unrelated bundle"* && -L $dev ]]
  [[ "$(cat "$release/keep")" == release && ! -e .nsh/out/self-host.json ]]
}

@test "the Dev profile stays quoted and optional features keep the Dev signature" {
  mkdir -p target/debug
  cat > target/debug/factory-desktop <<'SH'
#!/bin/bash
# BRUK-CHANNEL:dev!
printf '<%s>' "$@"
SH
  chmod +x target/debug/factory-desktop
  for flags in "" unreleased; do
    export BRUK_FEATURES="$flags"
    run bash scripts/run-signed-dev.sh --dev-profile "UI Tests"
    [[ $status == 0 && $output == '<--dev-profile><UI Tests>' ]]
  done
  grep -Fx 'cargo build -p factory-desktop' calls
  grep -Fx 'cargo build -p factory-desktop --features unreleased' calls
  [[ "$(grep -Fc -- '--identifier dev.frithuz.bruk.dev ' calls)" == 2 ]]
  run bash scripts/run-signed-dev.sh --dev-profile
  [[ $status == 2 ]]
}
