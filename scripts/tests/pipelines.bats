#!/usr/bin/env bats

load repo

setup() {
  cd "$BATS_TEST_DIRNAME/../.."
  set -o pipefail
}

# pnpm also lists skipped tasks for packages without the named script.
plan() {
  pnpm pipeline --dry-run --json "$@" |
    jq '[.tasks[] | select(.missingScript | not)]'
}

@test "changes inside any workspace package still select the repository checks" {
  local root="$PWD" manifest
  setup_test_repo
  (cd "$root" && tar -cf - package.json pnpm-workspace.yaml pnpm-lock.yaml \
    crates/*/package.json examples/native-module/package.json scripts/package.json) | tar -xf -
  git add .
  test_commit manifests
  plan --base HEAD | jq -e 'length == 0'
  plan --full > "$BATS_TEST_TMPDIR/full"
  for manifest in crates/*/package.json examples/native-module/package.json scripts/package.json; do
    echo "$manifest"
    touch "${manifest%/*}/changed"
    plan --base HEAD | diff -u "$BATS_TEST_TMPDIR/full" -
    rm "${manifest%/*}/changed"
  done
}

# pnpm replays logs on cache hits. Record actual script invocations outside the checkout.
expect_lint_runs() {
  : > "$LINT_CALLS"
  pnpm pipeline lint-checks --full --offline --ignore-scripts --workspace-concurrency 1
  diff -u <(for task in "$@"; do echo "$task"; done | LC_ALL=C sort) \
          <(LC_ALL=C sort "$LINT_CALLS")
}

@test "lint checks reuse results until their workspace inputs change" {
  local root="$PWD"
  setup_test_repo
  export LINT_CALLS="$BATS_TEST_TMPDIR/calls"
  cp "$root"/{pnpm-workspace.yaml,.gitignore} .
  mkdir -p crates/example/src scripts
  cp "$root/scripts/package.json" scripts/
  jq '{private, packageManager, scripts} |
    .scripts |= with_entries(.value = "echo \(.key) >> \"$LINT_CALLS\"")' "$root/package.json" > package.json
  # Cargo.toml is only a cache input in this fixture.
  pnpm config delete --location=project cargo
  pnpm install --lockfile-only --no-frozen-lockfile --offline --ignore-scripts
  git add .
  test_commit fixture

  expect_lint_runs lint:modules lint:protocol repo:fmt:check repo:lint:licenses repo:lint:nsh
  touch README.md
  expect_lint_runs
  touch crates/example/src/lib.rs
  expect_lint_runs repo:fmt:check
  touch crates/example/Cargo.toml
  expect_lint_runs repo:fmt:check lint:modules repo:lint:licenses
  mkdir -p .cargo
  touch .cargo/frithuz.toml
  expect_lint_runs repo:fmt:check lint:modules repo:lint:licenses
  touch deny.toml
  expect_lint_runs repo:lint:licenses
  touch channels.json
  expect_lint_runs repo:lint:nsh
  touch scripts/check-module-protocol.mjs
  expect_lint_runs lint:protocol
}

@test "the default pipeline includes the root and builds both help servers" {
  plan default --full | jq -e '
    def task($name): .[] | select(.script == $name);
    (task("test").project == ".") and
    (task("test:native-modules:workspace").project == "examples/native-module") and
    (task("test:help:headless").dependsOn == [{project: "scripts", script: "build:headless"}]) and
    (task("test:help:desktop").dependsOn == [{project: "scripts", script: "build:workspace"}]) and
    (task("test:startup:dev").dependsOn == task("test:help:desktop").dependsOn)'
}

@test "macOS CI shares the SDK build and gates only the workspace checks on nextest's build" {
  plan native-modules --full > "$BATS_TEST_TMPDIR/native"
  plan test-macos --full | jq -e --slurpfile native "$BATS_TEST_TMPDIR/native" '
    def after($deps): map(select(.dependsOn == $deps) | .script) | sort;
    (map(select(.project == "examples/native-module")) == $native[0]) and
    (map(select(.project != "examples/native-module")) |
      after([]) == ["build:tests", "lint", "lint:desktop", "test:ci:scripts", "test:rustfs"] and
      after([{project: "scripts", script: "build:tests"}]) == [
        "test:ci:help:desktop", "test:ci:help:headless", "test:ci:startup:dev", "test:ci:workspace"
      ])'
}

@test "offline and Linux checks select the right Langfuse consumers" {
  plan telemetry --full | jq -e '
    [ .[] | select(.script == "test:telemetry").project ] | sort ==
      ["crates/factory-bundle", "crates/factory-module-langfuse"]'
  plan lint-linux --full | jq -e '
    [ .[] | select(.script == "test:langfuse").project ] | sort ==
      ["crates/factory-module-langfuse", "crates/factory-modules"]'
}

@test "the default and standalone SDK suites share one build and the same checks" {
  plan native-modules --full > "$BATS_TEST_TMPDIR/standalone"
  pnpm --filter @bruk/native-module --fail-if-no-match run --dry-run --json '/^test:(native-sdk|module-conformance):/' |
    jq -e --slurpfile standalone "$BATS_TEST_TMPDIR/standalone" '
      .tasks == $standalone[0] and
      ([.tasks[] | select(.script == "build:native-modules")] | length == 1) and
      ([.tasks[] | select(.script | startswith("test:"))] |
        length == 6 and all(.dependsOn == [{project: "examples/native-module", script: "build:native-modules"}]))'
}
