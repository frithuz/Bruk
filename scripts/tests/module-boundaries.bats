#!/usr/bin/env bats

crate() {
  mkdir -p "members/$1/src"
  touch "members/$1/src/lib.rs"
  cat > "members/$1/Cargo.toml" <<EOF
[package]
name = "$2"
version = "0.1.0"
edition = "2024"
EOF
}

setup() {
  checker="$BATS_TEST_DIRNAME/../check-module-boundaries.sh"
  root="$BATS_TEST_TMPDIR/module workspace"
  mkdir "$root"
  cd "$root"
  cat > Cargo.toml <<'EOF'
[workspace]
resolver = "3"
members = ["members/*"]

[workspace.dependencies]
hidden = { package = "factory-core", path = "members/host" }
EOF
  crate host factory-core
  crate api factory-module-api
  crate protocol factory-module-protocol
  crate sdk factory-module-sdk
  crate shared factory-acp
  crate builtin factory-module-example
  crate third-party external
}

check_boundaries() {
  cargo generate-lockfile --offline
  run bash "$checker" --root "$root"
  echo "$output"
}

@test "each module layer can use its allowed Bruk packages and external crates under any name" {
  cat >> members/api/Cargo.toml <<'EOF'
[dependencies]
factory-alias = { package = "external", path = "../third-party" }
EOF
  for member in shared protocol sdk builtin; do
    cat >> "members/$member/Cargo.toml" <<'EOF'
[dependencies]
api = { package = "factory-module-api", path = "../api" }
EOF
  done
  echo 'factory-acp = { path = "../shared" }' >> members/builtin/Cargo.toml
  echo 'factory-module-protocol = { path = "../protocol" }' >> members/sdk/Cargo.toml
  check_boundaries
  [[ $status == 0 && $output == *'hold for 5 crate(s)'* ]]
}

@test "all illegal declarations use their actual package names, kinds and manifests" {
  cat >> members/api/Cargo.toml <<'EOF'
[dependencies]
factory-core = { path = "../host", optional = true }
[dev-dependencies]
factory-core = { path = "../host" }
EOF
  cat >> members/protocol/Cargo.toml <<'EOF'
[dev-dependencies]
shared = { package = "factory-acp", path = "../shared" }
EOF
  cat >> members/sdk/Cargo.toml <<'EOF'
[build-dependencies]
factory-acp = { path = "../shared" }
EOF
  cat >> members/shared/Cargo.toml <<'EOF'
[dependencies]
hidden.workspace = true
EOF
  cat >> members/builtin/Cargo.toml <<'EOF'
[dependencies]
factory-module-protocol = { path = "../protocol" }
EOF
  check_boundaries
  [[ $status == 1 ]]
  [[ $output == *'factory-module-api depends on factory-core in [dependencies] of members/api/Cargo.toml'* ]]
  [[ $output == *'factory-module-api depends on factory-core in [dev-dependencies] of members/api/Cargo.toml'* ]]
  [[ $output == *'factory-module-protocol depends on factory-acp in [dev-dependencies] (as `shared`) of members/protocol/Cargo.toml'* ]]
  [[ $output == *'factory-module-sdk depends on factory-acp in [build-dependencies] of members/sdk/Cargo.toml'* ]]
  [[ $output == *'factory-acp depends on factory-core in [dependencies] (as `hidden`) of members/shared/Cargo.toml'* ]]
  [[ $output == *'factory-module-example depends on factory-module-protocol in [dependencies] of members/builtin/Cargo.toml'* ]]
}

@test "an inactive target cannot hide a renamed build dependency inherited from the workspace" {
  cat >> members/builtin/Cargo.toml <<'EOF'
[target.'cfg(target_os = "none")'.build-dependencies]
hidden.workspace = true
EOF
  check_boundaries
  [[ $status == 1 ]]
  [[ $output == *'factory-module-example depends on factory-core in [target.cfg(target_os = "none").build-dependencies] (as `hidden`) of members/builtin/Cargo.toml'* ]]
}

@test "a missing API workspace member fails closed" {
  mv members/api outside
  check_boundaries
  [[ $status == 1 && $output == *'factory-module-api is not a workspace member'* ]]
}

@test "a Cargo metadata failure propagates" {
  echo 'invalid manifest' >> members/host/Cargo.toml
  run bash "$checker" --root "$root"
  [[ $status != 0 && $output == *'members/host/Cargo.toml'* && $output != *'boundaries hold'* ]]
}
