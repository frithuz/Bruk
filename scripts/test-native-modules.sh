#!/usr/bin/env bash
# Pipeline tasks run in separate processes. Give this run a private place
# to share its built programs, including when two checkouts use one target.
set -euo pipefail
mkdir -p target
scratch=$(mktemp -d "$PWD/target/native-modules.XXXXXXXX")
trap 'rm -r "$scratch"' EXIT
export BRUK_TEST_MODULES="$scratch/packages"

pnpm pipeline "$1" --full --offline --no-cache --ignore-scripts --workspace-concurrency 1
