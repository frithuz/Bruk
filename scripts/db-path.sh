#!/usr/bin/env bash
# Resolve one existing database using Bruk's own profile and link checks. For the path alone
# in a command substitution, use pnpm --silent db:path with one explicit target.
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo run --quiet --locked -p factory-config --bin bruk-db-path -- "$@"
