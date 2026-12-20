#!/usr/bin/env bash
# Pipeline tasks run in separate processes. Give this run a private place
# to share its built programs, including when two checkouts use one target.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target
scratch=$(mktemp -d "$PWD/target/native-modules.XXXXXXXX")
trap 'rm -r "$scratch"' EXIT
export BRUK_TEST_MODULES="$scratch/packages"

if [[ $1 == workspace ]]; then
  # The default pipeline already performed its frozen install. Recursive run
  # follows the same dependsOn edges, including the one shared build.
  pnpm --filter @bruk/native-module --fail-if-no-match run --sequential --no-bail '/^test:(native-sdk|module-conformance):/'
else
  pnpm --filter @bruk/native-module --fail-if-no-match pipeline "$1" --full --offline --no-cache --ignore-scripts --workspace-concurrency 1
fi
