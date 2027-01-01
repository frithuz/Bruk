#!/usr/bin/env bats

setup() {
  bats_require_minimum_version 1.5.0
  root="$BATS_TEST_DIRNAME/../.."
  mkdir "$BATS_TEST_TMPDIR/release checkout"
  cd "$BATS_TEST_TMPDIR/release checkout"
  export CALLS="$PWD/calls" RUNNER_TEMP="$PWD/runner temp" VERIFIER_DIST="$PWD/output files"
  export RELEASE_TAG=v1.2.3-rc.1 SIGNING_IDENTITY="Example Developer ID"
  export CODE_REQUIREMENT='anchor apple generic and certificate leaf[subject.OU] = "AA99999999"'
  export API_KEY_ID=EXAMPLE API_ISSUER_ID=ISSUER
  export NAME="bruk-verify-$RELEASE_TAG-macos-arm64"
  unset FAIL ARCHS LIB
  mkdir scripts tools "$RUNNER_TEMP" "$VERIFIER_DIST"
  cp "$root/scripts/"{stage-verifier,nextest}.sh scripts/
  ln -s cargo tools/cargo-nextest
  cp "$root/channels.json" .
  for tool in codesign xcrun lipo otool uname cargo; do
    ln -s "$BATS_TEST_DIRNAME/fixtures/verifier-macos" "tools/$tool"
  done
  ln -s "$root/node_modules/.bin/jq" tools/jq
  echo fake > "$RUNNER_TEMP/signing.keychain-db"
  echo fake > "$RUNNER_TEMP/AuthKey.p8"
  export PATH="$PWD/tools:/usr/bin:/bin"
}

stage() {
  : > "$CALLS"
  run bash scripts/stage-verifier.sh
  echo "$output"
  cat "$CALLS"
}

refused() {
  stage
  [[ $status -ne 0 ]]
  [[ "$(tail -1 "$CALLS")" == "$1" ]]
  [[ -z "$(ls -A "$VERIFIER_DIST")" ]]
}

@test "stage the raw arm64 verifier and checksum only after checking its identity, ticket and behavior" {
  stage
  [[ $status -eq 0 ]]
  printf '%s\n' build arch links strip sign identity submit ticket tests > expected
  diff -u expected "$CALLS"
  cd "$VERIFIER_DIST"
  [[ -x "$NAME" && "$(cat "$NAME")" == raw-stripped-signed ]]
  [[ "$(ls -A)" == "$NAME"$'\n'"$NAME.sha256" ]]
  digest="$(printf raw-stripped-signed | shasum -a 256 | cut -d' ' -f1)"
  printf '%s  %s\n' "$digest" "$NAME" | cmp - "$NAME.sha256"
}

@test "refuse unsupported tags, absent signing materials and ad hoc identities before building" {
  RELEASE_TAG="../v1.0.0" refused ""
  RELEASE_TAG="1.0.0" refused ""
  CODE_REQUIREMENT="" refused ""
  SIGNING_IDENTITY=- refused ""
  rm "$RUNNER_TEMP/AuthKey.p8"
  refused ""
}

@test "refuse mixed architectures and dependencies on desktop frameworks" {
  ARCHS="x86_64 arm64" refused arch
  LIB="/System/Library/Frameworks/AppKit.framework/AppKit" refused links
}

@test "stop at each failed build, trust or command check without staging anything" {
  for failure in build strip sign identity submit reject no-id malformed ticket tests change; do
    echo "failure=$failure"
    case "$failure" in
      reject|no-id|malformed) FAIL="$failure" refused submit ;;
      change) FAIL="$failure" refused tests ;;
      *) FAIL="$failure" refused "$failure" ;;
    esac
  done
}

@test "never replace an existing verifier or a linked checksum" {
  echo prior > "$VERIFIER_DIST/$NAME"
  stage
  [[ $status -ne 0 && ! -s "$CALLS" && "$(cat "$VERIFIER_DIST/$NAME")" == prior ]]
  rm "$VERIFIER_DIST/$NAME"
  ln -s "$PWD/missing" "$VERIFIER_DIST/$NAME.sha256"
  stage
  [[ $status -ne 0 && ! -s "$CALLS" && ! -e missing && -L "$VERIFIER_DIST/$NAME.sha256" ]]
}

@test "a late conflict preserves the competing file or directory and rolls back a partial release" {
  FAIL=late-binary stage
  [[ $status -ne 0 && "$(cat "$VERIFIER_DIST/$NAME")" == prior ]]
  [[ ! -e "$VERIFIER_DIST/$NAME.sha256" ]]
  rm "$VERIFIER_DIST/$NAME"

  FAIL=late-directory stage
  [[ $status -ne 0 && ! -e "$VERIFIER_DIST/$NAME" ]]
  [[ -d "$VERIFIER_DIST/$NAME.sha256" && -z "$(ls -A "$VERIFIER_DIST/$NAME.sha256")" ]]
}

@test "rollback never unlinks a replacement verifier" {
  cat > tools/ln <<'SH'
#!/bin/bash
set -eu
if [[ "$1" == *.sha256 ]]; then
  rm "$VERIFIER_DIST/$NAME"
  echo replacement > "$VERIFIER_DIST/$NAME"
  exit 17
fi
exec /bin/ln "$@"
SH
  chmod +x tools/ln
  stage
  [[ $status -ne 0 && "$(cat "$VERIFIER_DIST/$NAME")" == replacement ]]
  [[ ! -e "$VERIFIER_DIST/$NAME.sha256" ]]
}
