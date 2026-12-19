#!/usr/bin/env bats

setup() {
  root="$BATS_TEST_DIRNAME/../.."
  mkdir -p "$BATS_TEST_TMPDIR/checkout with spaces/scripts"
  cd "$BATS_TEST_TMPDIR/checkout with spaces"
  cp "$root"/{build-channel,channels.json,nsh.json} .
  cp "$root"/scripts/{channel,nsh,run-signed-dev}.sh scripts/
  ln -s "$root/node_modules" .
  export GITHUB_ACTIONS=true GITHUB_WORKSPACE="$PWD"
  export RELEASE_VERSION=1.2.3-rc.2 UPDATER_PUBLIC_KEY=$'abc \ndef'
  export PATH="$PWD:$PATH"
  printf '#!/bin/sh\ntouch invoked\n' > cargo
  chmod +x cargo
  export NSH_BIN="$PWD/cargo"
  touch Cargo.lock
}

set_version() {
  jq --arg version "$RELEASE_VERSION" '.version = $version' nsh.json > stamped
  mv stamped nsh.json
}

@test "a version, feature or environment override cannot promote Dev" {
  set_version
  export BRUK_CHANNEL=release BRUK_FEATURES=unreleased
  cp nsh.json original
  bash scripts/channel.sh validate dev
  run bash scripts/channel.sh validate release
  [ "$status" -ne 0 ]
  cmp original nsh.json
  [ "$(cat build-channel)" = dev ]
}

@test "Dev and Native Shell reject conflicting settings before compiling" {
  cp nsh.json original
  for bad in 'del(.version)' '.id = "stale"' '.icon = ""' '.window.restoreBounds = true' \
             '.dataDir = null' '.logDir = "shared"' '.updater = {}'; do
    jq "$bad" original > nsh.json
    run bash scripts/run-signed-dev.sh
    [ "$status" -ne 0 ]
    run bash scripts/nsh.sh run
    [ "$status" -ne 0 ]
    [ ! -e invoked ]
  done
  mv original nsh.json
  jq '.release.id = .dev.id' "$root/channels.json" > channels.json
  run bash scripts/channel.sh validate dev
  [ "$status" -ne 0 ]
  rm channels.json
  run bash scripts/channel.sh validate dev
  [ "$status" -ne 0 ]
}

@test "stamping requires the release workspace, matching version and public key" {
  run bash scripts/channel.sh stamp-release
  [ "$status" -ne 0 ]
  set_version
  cp nsh.json original
  for bad in GITHUB_WORKSPACE=/ GITHUB_ACTIONS=false UPDATER_PUBLIC_KEY=' ' RELEASE_VERSION=2.3.4; do
    run env "$bad" bash scripts/channel.sh stamp-release
    [ "$status" -ne 0 ]
    cmp original nsh.json
    [ "$(cat build-channel)" = dev ]
  done
}

@test "Release packaging uses the other identity and rejects stale updater settings" {
  set_version
  bash scripts/channel.sh stamp-release
  bash scripts/channel.sh validate release
  jq -e --slurpfile channels channels.json '
    .id == $channels[0].release.id and .window.restoreBounds and
    .updater == {github: "frithuz/Bruk", publicKey: "abcdef"}
  ' nsh.json
  run bash scripts/nsh.sh run
  [ "$status" -ne 0 ]
  [ ! -e invoked ]
  bash scripts/nsh.sh package
  [ -e invoked ]
  rm invoked
  jq '.updater.github = "other/feed"' nsh.json > stale
  mv stale nsh.json
  run bash scripts/nsh.sh package
  [ "$status" -ne 0 ]
  [ ! -e invoked ]
}

@test "nsh uses the validated checkout and refuses entry and identity overrides" {
  for flag in --id --name --app-version --icon --build; do
    run bash scripts/nsh.sh package --target macos "$flag" other
    [ "$status" -ne 0 ]
    run bash scripts/nsh.sh package --target=macos "$flag=other"
    [ "$status" -ne 0 ]
  done
  run bash scripts/nsh.sh package --target macos ../other
  [ "$status" -ne 0 ]
  run bash scripts/nsh.sh package --target macos -- ../other
  [ "$status" -ne 0 ]
  run bash scripts/nsh.sh run --name=Bruk
  [ "$status" -ne 0 ]
  [ ! -e invoked ]
  cat > cargo <<'SH'
#!/bin/sh
[ "$PWD" -ef "$GITHUB_WORKSPACE" ] || exit 1
printf '<%s>\n' "$@"
SH
  cd ..
  run bash "$GITHUB_WORKSPACE/scripts/nsh.sh" package --target macos --sign - --out 'output dir'
  [ "$status" = 0 ]
  run bash "$GITHUB_WORKSPACE/scripts/nsh.sh" run --target macos -- --dev-profile "UI tests"
  [ "$status" = 0 ]
  [ "$output" = $'<run>\n<--target>\n<macos>\n<-->\n<--dev-profile>\n<UI tests>' ]
}
