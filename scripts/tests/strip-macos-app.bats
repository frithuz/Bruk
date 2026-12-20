#!/usr/bin/env bats

setup_file() {
  # On a fresh checkout rustc can ask xcrun for the SDK while linking the
  # bundle verifier. Build it before putting the fixture tools on PATH.
  if [[ -x /usr/bin/plutil ]]; then
    cd "$BATS_TEST_DIRNAME/../.."
    CARGO_BUILD_JOBS=2 cargo build --quiet --offline --locked -p factory-bundle
  fi
}

setup() {
  bats_require_minimum_version 1.5.0
  root="$BATS_TEST_DIRNAME/../.."
  mkdir "$BATS_TEST_TMPDIR/strip fixture"
  cd "$BATS_TEST_TMPDIR/strip fixture"
  bundle="$PWD/out/Bruk Dev.app"
  executable="$bundle/Contents/MacOS/BrukDev"
  unset FAIL_NM FAIL_STRIP EXTRA_WARNING KEEP_OSO FAIL_SIGN
  export FAKE_LOG="$PWD/calls" CARGO_BUILD_JOBS=2
  mkdir tools
  cat > tools/xcrun <<'SH'
#!/bin/bash
echo "xcrun $*" >> "$FAKE_LOG"
[[ $# == 3 ]] || exit 2
case "$1 $2" in
  "nm -ap")
    if [[ -n "$FAIL_NM" ]]; then exit 17; fi
    cat "$3"
    ;;
  "strip -S")
    if [[ -n "$FAIL_STRIP" ]]; then
      echo "strip: can't open file: $3" >&2
      exit 1
    fi
    echo "strip: warning: changes being made to the file will invalidate the code signature in: $3" >&2
    if [[ -n "$EXTRA_WARNING" ]]; then echo "$EXTRA_WARNING" >&2; fi
    if [[ -z "$KEEP_OSO" ]]; then
      awk '$5 != "OSO"' "$3" > "$3.stripped"
      cat "$3.stripped" > "$3"
      rm "$3.stripped"
    fi
    ;;
  *) exit 2 ;;
esac
SH
  cat > tools/codesign <<'SH'
#!/bin/bash
echo "codesign $*" >> "$FAKE_LOG"
[[ $# == 6 ]] || exit 2
if [[ -n "$FAIL_SIGN" ]]; then exit 19; fi
SH
  chmod +x tools/xcrun tools/codesign
  export PATH="$PWD/tools:$PATH"
}

make_bundle() {
  [[ -x /usr/bin/plutil ]] || skip "the unsigned bundle verifier needs Apple's plutil"
  local contents="$bundle/Contents"
  mkdir -p "$contents/Resources/nsh"
  jq '{
    CFBundleExecutable: "BrukDev", CFBundleIconFile: "AppIcon",
    CFBundleDisplayName: .name, CFBundleName: .name, CFBundleIdentifier: .id,
    CFBundleShortVersionString: .version, CFBundleVersion: (.build | tostring)
  }' "$root/nsh.json" > info.json
  /usr/bin/plutil -convert xml1 -o "$contents/Info.plist" info.json
  echo icon > "$contents/Resources/AppIcon.icns"
  cp "$root/nsh.json" "$contents/Resources/nsh/app.json"
}

fake_app() {
  make_bundle
  mkdir -p "$bundle/Contents/MacOS"
  cat > "$executable" <<'NM'
0000000000000000 - 00 0000    SO /build/crates/factory-app/src/
0000000065a0c3b2 - 03 0001   OSO /build/target/release/deps/factory_app-1234.o
0000000100001000 T _main
BRUK-CHANNEL:dev!
NM
  chmod +x "$executable"
}

strip_app() {
  run --separate-stderr bash "$root/scripts/strip-macos-app.sh" "$bundle"
  echo "$output"
  echo "$stderr"
  if [[ -f calls ]]; then cat calls; fi
}

expect_signed() {
  cat > expected <<EOF
xcrun nm -ap $executable
xcrun strip -S $executable
xcrun nm -ap $executable
codesign --force --sign - --preserve-metadata=identifier,entitlements,requirements,flags,runtime --timestamp=none $bundle
EOF
  diff -u expected calls
}

@test "strip removes debug entries, checks again, then signs the bundle with preserved metadata" {
  fake_app
  strip_app
  [[ $status == 0 && $output == *"(1 debug map entries before, none after)"* ]]
  [[ $stderr != *"invalidate the code signature"* ]]
  [[ "$(cat "$executable")" != *OSO* && "$(cat "$executable")" == *_main* ]]
  expect_signed
}

@test "strip reports warnings unrelated to signature invalidation" {
  fake_app
  export EXTRA_WARNING="strip: warning: something else"
  strip_app
  [[ $status == 0 && $stderr == *"$EXTRA_WARNING"* ]]
}

@test "strip signs the bundle again even when there were no debug entries" {
  fake_app
  printf '0000000100001000 T _main\nBRUK-CHANNEL:dev!\n' > "$executable"
  strip_app
  [[ $status == 0 && $output == *"(0 debug map entries before, none after)"* ]]
  expect_signed
}

@test "strip refuses to sign when debug entries remain" {
  fake_app
  export KEEP_OSO=1
  strip_app
  [[ $status == 1 && $stderr == *"still has 1 debug map entries (OSO stabs) after stripping"* ]]
  [[ "$(cat calls)" != *codesign* ]]
}

@test "strip reports tool errors without signing" {
  fake_app
  export FAIL_STRIP=1
  strip_app
  [[ $status == 1 && $stderr == *"strip: can't open file"* && $stderr == *"couldn't strip the debug info from"* ]]
  [[ "$(cat calls)" != *codesign* ]]
}

@test "strip refuses a bundle without its executable before calling any tools" {
  make_bundle
  strip_app
  [[ $status == 1 && $stderr == *"no executable at $executable"* && ! -e calls ]]
}

@test "strip refuses a missing bundle before calling any tools" {
  strip_app
  [[ $status == 1 && $stderr == *"app bundle not found at $bundle"* && ! -e calls ]]
}

@test "strip propagates nm failure before modifying the executable" {
  fake_app
  export FAIL_NM=1
  strip_app
  [[ $status == 17 && "$(cat calls)" == "xcrun nm -ap $executable" ]]
}

@test "strip propagates codesign failure after the second inspection" {
  fake_app
  export FAIL_SIGN=1
  strip_app
  [[ $status == 19 && $output != *"signed $bundle"* ]]
  expect_signed
}
