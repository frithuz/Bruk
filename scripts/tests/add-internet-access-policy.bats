#!/usr/bin/env bats

setup() {
  bats_require_minimum_version 1.5.0
  root="$BATS_TEST_DIRNAME/../.."
  policy="$root/assets/InternetAccessPolicy.plist"
  bundle="$BATS_TEST_TMPDIR/package output/Bruk.app"
  copied="$bundle/Contents/Resources/InternetAccessPolicy.plist"
  cd "$BATS_TEST_TMPDIR"
  unset INTERNET_ACCESS_POLICY
}

add_policy() {
  run --separate-stderr bash "$root/scripts/add-internet-access-policy.sh" "$bundle"
  echo "$output"
  echo "$stderr"
}

@test "the Internet Access Policy has Little Snitch's application and connection keys" {
  [[ -x /usr/bin/plutil ]] || skip "converting the policy needs Apple's plutil"
  /usr/bin/plutil -convert json -o policy.json "$policy"
  jq -e '
    def nonempty: type == "string" and test("\\S");
    (.DeveloperName | nonempty) and (.Website | nonempty) and (.ApplicationDescription | nonempty) and
    (.Connections | type == "array" and length > 0 and
      all(.[]; has("Host") and (.Purpose | nonempty) and
        (.DenyConsequences | startswith("If you deny these connections"))))
  ' policy.json
}

@test "packaging copies the Internet Access Policy byte for byte into the bundle resources" {
  mkdir -p "$bundle/Contents/Resources"
  add_policy
  [[ $status == 0 && $output == *"Added the Internet Access Policy"* ]]
  cmp "$policy" "$copied"
}

@test "packaging creates the resources directory when absent" {
  mkdir -p "$bundle/Contents"
  add_policy
  [[ $status == 0 && -f $copied ]]
  cmp "$policy" "$copied"
}

@test "adding the policy refuses a missing bundle without creating it" {
  add_policy
  [[ $status == 1 && $stderr == *"app bundle not found at $bundle"* && ! -e $bundle ]]
}

@test "adding the policy reports a missing file without copying anything" {
  mkdir -p "$bundle/Contents"
  export INTERNET_ACCESS_POLICY="$PWD/missing.plist"
  add_policy
  [[ $status == 1 && $stderr == *"no Internet Access Policy at $INTERNET_ACCESS_POLICY"* && ! -e $copied ]]
}

@test "adding the policy fails if plutil rejects a malformed property list" {
  command -v plutil >/dev/null || skip "plutil is unavailable"
  mkdir -p "$bundle/Contents"
  export INTERNET_ACCESS_POLICY="$PWD/broken.plist"
  echo '<plist><dict><key>Connections</key></plist>' > "$INTERNET_ACCESS_POLICY"
  add_policy
  [[ $status != 0 && $output != *"Added the Internet Access Policy"* ]]
}

@test "adding the policy propagates a failed copy" {
  mkdir -p "$bundle/Contents"
  printf '#!/bin/sh\nexit 23\n' > cp
  chmod +x cp
  export PATH="$PWD:$PATH"
  add_policy
  [[ $status == 23 && $output != *"Added the Internet Access Policy"* && ! -e $copied ]]
}
