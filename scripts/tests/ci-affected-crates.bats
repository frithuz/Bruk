#!/usr/bin/env bats
# Tests for scripts/ci-affected-crates.sh, which picks the crates CI lints and tests. Run them with
# the other script tests (pnpm test:scripts), or alone: pnpm exec bats scripts/tests.

SCRIPT="$BATS_TEST_DIRNAME/../ci-affected-crates.sh"
REPO_ROOT="$(cd "$BATS_TEST_DIRNAME/../.." && pwd)"

# A small workspace that uses real crate names, so the script's domain, macOS-sensitive and
# test-excluded lists apply to it:
#   factory-types   domain, macOS-sensitive; nothing
#   factory-config  domain, macOS-sensitive; depends on factory-types
#   factory-chat    domain, macOS-sensitive; depends on factory-config
#   factory-flags   domain, no lib tests; dev-depends on factory-types
#   factory-app     UI; depends on factory-chat, and on factory-flags on macOS only
#   factory-desktop binary only, never tested; depends on factory-app
write_workspace() {
  mkdir -p "$REPO"
  cat >"$REPO/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = [
    "crates/factory-types",
    "crates/factory-config",
    "crates/factory-chat",  # a comment
    "crates/factory-flags",
    "crates/factory-app",
    "crates/factory-desktop",
]
default-members = ["crates/factory-desktop"]

[workspace.package]
version = "0.0.0"
edition = "2024"
EOF
  echo "version = 4" >"$REPO/Cargo.lock"
  echo "# test" >"$REPO/README.md"
  write_crate factory-types lib <<'EOF'
[package]
name = "factory-types"
version.workspace = true

[dependencies]
serde = { version = "1", features = ["derive"] }
EOF
  write_crate factory-config lib <<'EOF'
[package]
name = "factory-config"

[lib]
doctest = false

[dependencies]
factory-types.workspace = true
EOF
  write_crate factory-chat lib <<'EOF'
[package]
name = "factory-chat"

[dependencies]
factory-config = { path = "../factory-config" }
EOF
  write_crate factory-flags lib <<'EOF'
[package]
name = "factory-flags"

[lib]
test = false

[dev-dependencies]
factory-types.workspace = true
EOF
  # Integration tests only: factory-app is testable without a lib target of note.
  write_crate factory-app tests <<'EOF'
[package]
name = "factory-app"

[dependencies]
factory-chat.workspace = true

[target.'cfg(target_os = "macos")'.dependencies]
factory-flags.workspace = true
EOF
  write_crate factory-desktop bin <<'EOF'
[package]
name = "factory-desktop"

[[bin]]
name = "factory-desktop"
path = "src/main.rs"
test = false

[dependencies]
factory-app.workspace = true
EOF
}

# write_crate <name> <lib|tests|bin>: writes the crate with the manifest on stdin, and a lib.rs,
# an integration test or a main.rs.
write_crate() {
  local crate="$REPO/crates/$1"
  mkdir -p "$crate/src"
  cat >"$crate/Cargo.toml"
  case "$2" in
    lib) echo >"$crate/src/lib.rs" ;;
    tests) mkdir -p "$crate/tests" && echo >"$crate/tests/flows.rs" ;;
    bin) echo "fn main() {}" >"$crate/src/main.rs" ;;
  esac
}

# commit <message> [<path> <content>]...: writes each file and commits everything.
commit() {
  local message="$1"
  shift
  while [[ $# -gt 0 ]]; do
    mkdir -p "$(dirname "$REPO/$1")"
    printf '%s\n' "$2" >"$REPO/$1"
    shift 2
  done
  git -C "$REPO" add -A
  git -C "$REPO" commit -q --allow-empty -m "$message"
}

setup() {
  # Keep git off this machine's config, so the developer's identity, commit signing, hooks or
  # init.defaultBranch can't decide whether the tests pass.
  local var
  for var in $(compgen -e); do
    case "$var" in GIT_*) unset "$var" ;; esac
  done
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
  export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com

  # A copy of the script in a repository of its own, since it reads the workspace it sits in.
  REPO="$BATS_TEST_TMPDIR/repo"
  write_workspace
  mkdir -p "$REPO/scripts"
  cp "$SCRIPT" "$REPO/scripts/ci-affected-crates.sh"
  git -C "$REPO" init -q -b main
  commit init
  BASE="$(git -C "$REPO" rev-parse HEAD)"
}

# plan <arg>...: runs the script in the throwaway workspace, leaving what it printed in $output
# and what it wrote for GitHub Actions in the file outputs reads.
plan() {
  : >"$BATS_TEST_TMPDIR/github_output"
  run bash "$REPO/scripts/ci-affected-crates.sh" "$@" --github-output "$BATS_TEST_TMPDIR/github_output"
  if [[ "$status" -ne 0 ]]; then
    echo "exit $status: $output"
    return 1
  fi
}

# plan_change [<path> <content>]...: commits the files and plans that commit.
plan_change() {
  local base
  base="$(git -C "$REPO" rev-parse HEAD)"
  commit change "$@"
  plan --base "$base" --head HEAD
}

# expect <output> <value>: fails unless the plan gave that output that value.
expect() {
  local actual
  actual="$(sed -n "s/^$1=//p" "$BATS_TEST_TMPDIR/github_output")"
  if [[ "$actual" != "$2" ]]; then
    echo "$1: expected '$2', got '$actual'"
    return 1
  fi
}

expect_printed() {
  if [[ "$output" != *"$1"* ]]; then
    echo "expected '$1' in: $output"
    return 1
  fi
}

expect_full_workspace() {
  expect full_workspace true
  expect macos_clippy_args "--workspace"
  expect macos_test_args "--workspace --exclude factory-desktop"
  expect run_ui_stress true
  expect ui_stress_args "-p factory-app --test flows"
  expect domain_clippy_args "-p factory-chat -p factory-config -p factory-flags -p factory-types"
  expect domain_test_args "-p factory-chat -p factory-config -p factory-types"
}

@test "a leaf change reaches every crate that depends on it" {
  plan_change crates/factory-types/src/lib.rs "// changed"
  expect full_workspace false
  expect domain_clippy_args "-p factory-chat -p factory-config -p factory-flags -p factory-types"
  # factory-flags has no lib tests, so it's linted but not tested.
  expect domain_test_args "-p factory-chat -p factory-config -p factory-types"
  # macOS lints the UI crates and the macOS-sensitive domain crates, and never tests
  # factory-desktop.
  expect macos_clippy_args "-p factory-app -p factory-chat -p factory-config -p factory-desktop -p factory-types"
  expect macos_test_args "-p factory-app -p factory-chat -p factory-config -p factory-types"
  local name
  for name in run_domain_clippy run_domain_test run_macos_clippy run_macos_test; do
    expect "$name" true
  done
}

@test "a dependency on one platform only still counts" {
  plan_change crates/factory-flags/src/lib.rs "// changed"
  expect domain_clippy_args "-p factory-flags"
  expect run_domain_test false
  expect macos_clippy_args "-p factory-app -p factory-desktop"
}

@test "a UI change runs only on macOS" {
  plan_change crates/factory-app/src/ui.rs "// new"
  expect run_domain_clippy false
  expect run_domain_test false
  expect domain_test_args ""
  expect macos_clippy_args "-p factory-app -p factory-desktop"
  expect macos_test_args "-p factory-app"
}

@test "a change to UI test binaries' own files stresses those binaries alone" {
  commit "more binaries" crates/factory-app/tests/other.rs "// other" \
    crates/factory-app/tests/suite/main.rs "mod part;" crates/factory-app/tests/suite/part.rs "// part"
  plan_change crates/factory-app/tests/flows.rs "// changed" crates/factory-app/tests/suite/part.rs "// changed"
  expect run_macos_test true
  expect macos_test_args "-p factory-app"
  expect run_ui_stress true
  expect ui_stress_args "-p factory-app --test flows --test suite"
}

@test "a change every UI test binary is built from stresses them all" {
  commit "more binaries" crates/factory-app/tests/other.rs "// other" \
    crates/factory-app/tests/common/mod.rs "// shared" crates/factory-app/tests/suite/main.rs "// suite"
  local path
  # What they share, the crate's own code, a crate it depends on, and what feeds it from outside
  # the crates.
  for path in crates/factory-app/tests/common/mod.rs crates/factory-app/src/ui.rs \
    crates/factory-types/src/lib.rs assets/icon.png; do
    plan_change "$path" "// changed" crates/factory-app/tests/flows.rs "// $path"
    expect run_ui_stress true
    expect ui_stress_args "-p factory-app --test flows --test other --test suite"
  done
}

@test "a change that doesn't reach the UI tests stresses none" {
  plan_change README.md "# changed"
  expect run_ui_stress false
  expect ui_stress_args ""
}

@test "a UI test binary the change removes isn't stressed" {
  commit "another binary" crates/factory-app/tests/other.rs "// other"
  local base
  base="$(git -C "$REPO" rev-parse HEAD)"
  rm "$REPO/crates/factory-app/tests/other.rs"
  commit "remove it"
  plan --base "$base" --head HEAD
  expect run_macos_test true
  expect run_ui_stress false
  expect ui_stress_args ""
}

@test "assets count as a change to the app" {
  plan_change assets/icon.png "png"
  expect macos_clippy_args "-p factory-app -p factory-desktop"
}

@test "a change outside the crates runs nothing" {
  plan_change README.md "# changed" docs/notes.md "x"
  expect_printed "no Rust crates affected"
  expect full_workspace false
  local name
  for name in run_domain_clippy run_domain_test run_macos_clippy run_macos_test; do
    expect "$name" false
  done
}

@test "dependency tables and values that span lines are read" {
  cat >"$REPO/crates/factory-chat/Cargo.toml" <<'EOF'
[package]
name = "factory-chat"

[dependencies]
serde = { version = "1", features = [
    "derive",  # a comment with a ] in it
    "rc",
] }

[dependencies.factory-config]
path = "../factory-config"
EOF
  commit "dependency tables"
  plan_change crates/factory-config/src/lib.rs "// changed"
  expect domain_clippy_args "-p factory-chat -p factory-config"
  expect macos_clippy_args "-p factory-app -p factory-chat -p factory-config -p factory-desktop"
}

@test "global trigger files run the whole workspace" {
  local path before
  for path in Cargo.lock channels.json build-channel .cargo/config.toml .config/nextest.toml rust-toolchain.toml clippy.toml \
    scripts/ci-affected-crates.sh .github/actions/setup-rust/action.yml; do
    # Append, so the script still runs after a change to itself.
    before=""
    if [[ -f "$REPO/$path" ]]; then before="$(cat "$REPO/$path")"; fi
    plan_change "$path" "$before
# changed"
    expect_printed "global trigger changed: $path"
    expect_full_workspace
  done
}

@test "pnpm's files run the whole workspace" {
  # pnpm installs the Rust toolchain, the crates and the tools, so a change to what it reads is a
  # setup change, like one to Cargo.lock or rust-toolchain.toml.
  local path
  for path in package.json pnpm-workspace.yaml pnpm-lock.yaml; do
    plan_change "$path" "# $path changed"
    expect_printed "global trigger changed: $path"
    expect_full_workspace
  done
}

@test "--full and a missing base run the whole workspace" {
  plan --full
  expect_full_workspace
  plan
  expect_full_workspace
}

@test "an unknown base falls back to the whole workspace" {
  plan --base 0000000000000000000000000000000000000000 --head HEAD
  expect_printed "git diff failed"
  expect_full_workspace
}

@test "--print prints one output alone" {
  run bash "$REPO/scripts/ci-affected-crates.sh" --full --print domain_test_args
  [ "$status" -eq 0 ]
  [ "$output" = "-p factory-chat -p factory-config -p factory-types" ]
}

@test "--print refuses a name that isn't an output" {
  run bash "$REPO/scripts/ci-affected-crates.sh" --full --print domain_tests
  [ "$status" -eq 2 ]
  expect_printed "--print takes one of: full_workspace"
}

@test "a crate name it can't pass to cargo is refused" {
  printf '[package]\nname = "factory types; rm"\n' >"$REPO/crates/factory-types/Cargo.toml"
  run bash "$REPO/scripts/ci-affected-crates.sh" --full
  [ "$status" -ne 0 ]
  expect_printed "invalid crate name 'factory types; rm'"
}

# The rest keep the script's lists and its reading of the manifests in step with this workspace.

@test "every crate directory is a workspace member" {
  source "$SCRIPT"
  local members on_disk
  members="$(load_workspace "$REPO_ROOT" | awk '$1 == "crate" { print $2 }' | LC_ALL=C sort)"
  on_disk="$(cd "$REPO_ROOT/crates" && for dir in */Cargo.toml; do echo "${dir%/Cargo.toml}"; done | LC_ALL=C sort)"
  [ "$members" = "$on_disk" ]
}

@test "logging runs on Linux for the relay and on macOS for Unified Logging" {
  source "$SCRIPT"
  in_list factory-logging "$DOMAIN_CRATES"
  in_list factory-logging "$MACOS_SENSITIVE_DOMAIN_CRATES"
}

@test "editing the managed trace fixture runs the Langfuse replay on Linux" {
  sed 's|    "crates/factory-types",|    "crates/factory-types", "crates/factory-module-langfuse",|' "$REPO/Cargo.toml" >"$REPO/tmp"
  mv "$REPO/tmp" "$REPO/Cargo.toml"
  write_crate factory-module-langfuse lib <<'EOF'
[package]
name = "factory-module-langfuse"
EOF
  commit langfuse
  plan_change scripts/telemetry/langfuse/managed.json '{}'
  expect domain_test_args "-p factory-module-langfuse"
}

@test "Linux tests the runner API and the desktop store and views stay independent of the worker" {
  source "$SCRIPT"
  in_list factory-runner-api "$DOMAIN_CRATES"
  if ! command -v cargo >/dev/null; then
    skip "needs cargo: run it through pnpm"
  fi
  # The store's own tests use real workers. Only normal dependencies reach the desktop.
  local dependents
  dependents="$(cd "$REPO_ROOT" && cargo tree --offline --locked --target aarch64-apple-darwin \
    -p factory-desktop --features unreleased --edges normal --invert factory-runner --prefix none)"
  grep -q '^factory-app ' <<<"$dependents"
  if grep -Eq '^factory-(store |ui-)' <<<"$dependents"; then
    echo "$dependents"
    return 1
  fi
}

@test "Linux tests the workflow runtime and its edits leave definitions and chat cached" {
  source "$SCRIPT"
  local workspace affected
  workspace="$(load_workspace "$REPO_ROOT")"
  affected="$(expand_reverse_deps factory-workflow-runtime "$workspace")"
  in_list factory-workflow-runtime "$DOMAIN_CRATES"
  in_list factory-store "$affected"
  in_list factory-app "$affected"
  if in_list factory-workflows "$affected" || in_list factory-chat "$affected"; then
    echo "$affected"
    return 1
  fi
}

@test "a project, workflow or chat UI edit reaches the app and desktop without the other views" {
  source "$SCRIPT"
  local workspace view affected
  workspace="$(load_workspace "$REPO_ROOT")"
  for view in factory-ui-projects factory-ui-workflows factory-ui-chat; do
    affected="$(expand_reverse_deps "$view" "$workspace")"
    [ "$(pkg_flags "$affected")" = "-p factory-app -p factory-desktop -p $view" ]
    [ -z "$(intersect "$affected" "$DOMAIN_CRATES")" ]
  done
}

@test "the crate lists name only workspace crates" {
  source "$SCRIPT"
  local crates crate entry mapped
  crates="$(load_workspace "$REPO_ROOT" | awk '$1 == "crate" { print $2 }')"
  for crate in $DOMAIN_CRATES $TEST_EXCLUDED_CRATES; do
    in_list "$crate" "$crates" || { echo "not a workspace crate: $crate"; return 1; }
  done
  for crate in $MACOS_SENSITIVE_DOMAIN_CRATES; do
    in_list "$crate" "$DOMAIN_CRATES" || { echo "not a domain crate: $crate"; return 1; }
  done
  for entry in $EXTRA_PATH_TO_CRATES; do
    mapped="${entry#*:}"
    for crate in ${mapped//,/ }; do
      in_list "$crate" "$crates" || { echo "not a workspace crate: $crate"; return 1; }
    done
  done
}

@test "the trigger files and paths exist" {
  source "$SCRIPT"
  local path entry
  for path in $GLOBAL_TRIGGER_FILES; do
    [[ -f "$REPO_ROOT/$path" ]] || { echo "no such file: $path"; return 1; }
  done
  for path in $GLOBAL_TRIGGER_PREFIXES; do
    [[ -d "$REPO_ROOT/$path" ]] || { echo "no such directory: $path"; return 1; }
  done
  # A folder (assets/) or a file (deny.toml).
  for entry in $EXTRA_PATH_TO_CRATES; do
    [[ -e "$REPO_ROOT/${entry%%:*}" ]] || { echo "no such file or folder: ${entry%%:*}"; return 1; }
  done
}

@test "the dependencies and tests it reads agree with cargo metadata" {
  if ! command -v cargo >/dev/null || ! command -v jq >/dev/null; then
    skip "needs cargo and jq: run it through pnpm"
  fi
  source "$SCRIPT"
  local metadata workspace expected actual crate
  metadata="$(cd "$REPO_ROOT" && cargo metadata --no-deps --offline --format-version 1)"
  workspace="$(load_workspace "$REPO_ROOT")"

  # Dependencies on workspace crates, the only ones that widen what a change affects.
  expected="$(jq -r '.packages[] | .name as $crate | .dependencies[] | select(.path != null)
    | "\($crate) \(.name)"' <<<"$metadata" | LC_ALL=C sort -u)"
  actual="$(awk '
    $1 == "crate" { workspace[$2] = 1 }
    $1 == "dep" { n++; from[n] = $2; to[n] = $3 }
    END { for (i = 1; i <= n; i++) if (to[i] in workspace) print from[i], to[i] }
  ' <<<"$workspace" | LC_ALL=C sort -u)"
  if [[ "$actual" != "$expected" ]]; then
    diff <(echo "$expected") <(echo "$actual") || true
    return 1
  fi

  # Crates with library or integration tests, less the ones CI never tests.
  expected="$(jq -r '.packages[] | select(any(.targets[];
    (.kind | index("test")) or ((.kind | map(test("lib|proc-macro")) | any) and .test))) | .name' \
    <<<"$metadata" | LC_ALL=C sort)"
  for crate in $TEST_EXCLUDED_CRATES; do
    expected="$(grep -vx "$crate" <<<"$expected" || true)"
  done
  actual="$(awk '$1 == "crate" && $4 == "true" { print $2 }' <<<"$workspace" | LC_ALL=C sort)"
  if [[ "$actual" != "$expected" ]]; then
    diff <(echo "$expected") <(echo "$actual") || true
    return 1
  fi
}

@test "manual and help client edits reach the relevant Linux and macOS tests" {
  sed 's|    "crates/factory-types",|    "crates/factory-types", "crates/factory-manual", "crates/factory-mcp",|' "$REPO/Cargo.toml" >"$REPO/tmp"
  mv "$REPO/tmp" "$REPO/Cargo.toml"
  write_crate factory-manual lib <<'EOF'
[package]
name = "factory-manual"
EOF
  write_crate factory-mcp lib <<'EOF'
[package]
name = "factory-mcp"
[dependencies]
factory-manual.workspace = true
EOF
  printf '\n[dependencies.factory-mcp]\nworkspace = true\n' >>"$REPO/crates/factory-app/Cargo.toml"
  printf '\n[dependencies.factory-manual]\nworkspace = true\n' >>"$REPO/crates/factory-app/Cargo.toml"
  commit manual crates/factory-app/tests/documentation_flows.rs "// Reader"
  plan_change man/README.md "# Manual"
  expect domain_test_args "-p factory-manual -p factory-mcp"
  expect macos_test_args "-p factory-app"
  expect ui_stress_args "-p factory-app --test documentation_flows --test flows"

  plan_change scripts/check-mcp.py "# Protocol test"
  expect domain_test_args "-p factory-mcp"
  expect macos_test_args "-p factory-app"
}
