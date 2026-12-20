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

@test "the default pipeline includes the root and builds both help servers" {
  plan default --full | jq -e '
    def task($name): .[] | select(.script == $name);
    (task("test").project == ".") and
    (task("test:native-modules:workspace").project == "examples/native-module") and
    (task("test:help:headless").dependsOn == [{project: "scripts", script: "build:headless"}]) and
    (task("test:help:desktop").dependsOn == [{project: "scripts", script: "build:workspace"}]) and
    (task("test:startup:dev").dependsOn == task("test:help:desktop").dependsOn)'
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
