#!/usr/bin/env bats

load repo

setup() {
  setup_test_repo
  manifest=crates/factory-desktop/Cargo.toml
  mkdir -p crates/factory-desktop
  cp "$scripts/../$manifest" "$manifest"
  cp "$scripts/../nsh.json" nsh.json
}

stamp() {
  run --separate-stderr bash "$scripts/stamp-version.sh" "$@"
  echo "stamp-version $* returned $status"
  echo "$output"
  echo "$stderr"
}

expect_stamp() {
  local version=${1#v}
  grep -qx 'version = "0\.0\.0"' "$manifest"
  sed 's/^version = "0\.0\.0"$/version = "'"$version"'"/' "$manifest" > expected
  cp nsh.json original.json
  stamp "$1"
  [[ $status == 0 && $output == *"Stamped release version $version "* ]]
  diff -u expected "$manifest"
  jq -e --slurpfile original original.json --arg version "$version" \
    '. == ($original[0] | .version = $version)' nsh.json
}

reject_stamp() {
  local diagnostic=$1
  shift
  cp "$manifest" original.toml
  cp nsh.json original.json
  stamp "$@"
  [[ $status == 1 && $stderr == *"$diagnostic"* ]]
  diff -u original.toml "$manifest"
  diff -u original.json nsh.json
  [[ ! -e Cargo.lock ]]
}

@test "stamp strips the tag prefix and updates the desktop manifest and nsh.json" {
  expect_stamp v1.4.2
}

@test "stamp accepts prerelease and build metadata" {
  expect_stamp 2.0.0-rc.1+build.7
}

@test "stamp changes only the package version" {
  cat > "$manifest" <<'EOF'
[package]
name = "factory-desktop"
version = "0.0.0"

[dependencies]
version = "9.9.9"
EOF
  expect_stamp 1.0.0
}

@test "stamp rejects invalid SemVer without changing either file" {
  for version in 1.2 v1.2.3.4 latest 1.2.3-; do
    reject_stamp "invalid SemVer version '${version#v}'" "$version"
  done
}

@test "stamp fails when only the dependencies table has a literal version" {
  cat > "$manifest" <<'EOF'
[package]
name = "factory-desktop"
version.workspace = true

[dependencies]
version = "9.9.9"
EOF
  reject_stamp "failed to locate [package] version" 1.0.0
}

@test "stamp needs exactly one argument" {
  reject_stamp "usage:"
  reject_stamp "usage:" 1.0.0 extra
}

@test "stamp refreshes only the desktop version in an existing Cargo.lock" {
  export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=3
  cat > Cargo.toml <<'EOF'
[workspace]
members = ["crates/*"]
resolver = "3"
EOF
  for name in factory-desktop factory-other; do
    mkdir -p "crates/$name/src"
    touch "crates/$name/src/lib.rs"
    cat > "crates/$name/Cargo.toml" <<EOF
[package]
name = "$name"
version = "0.0.0"
edition = "2024"
EOF
  done
  cargo generate-lockfile --offline
  sed '/^name = "factory-desktop"$/{
    n
    s/^version = "0\.0\.0"$/version = "1.2.3"/
  }' Cargo.lock > expected.lock
  grep -qx 'version = "1\.2\.3"' expected.lock
  expect_stamp v1.2.3
  diff -u expected.lock Cargo.lock
}
