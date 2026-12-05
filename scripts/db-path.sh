#!/usr/bin/env bash
# Prints the database path of the active Bruk folder: the one BRUK_HOME names, else the one the
# app's locator file names, else ~/Bruk. pnpm db:path prints the command it runs first, so for the
# path alone, as in $(…), run this script or `pnpm --silent db:path`.
set -euo pipefail

locator="$HOME/Library/Application Support/Bruk/location"
if [[ -n "${BRUK_HOME:-}" ]]; then
  echo "$BRUK_HOME/bruk.db"
elif [[ -s "$locator" ]]; then
  echo "$(head -n 1 "$locator")/bruk.db"
else
  echo "$HOME/Bruk/bruk.db"
fi
