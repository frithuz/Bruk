#!/usr/bin/env bash
set -euo pipefail

token="$(printf '%s' "${PNPR_TOKEN:-}" | tr -d '\r\n')"
unset PNPR_TOKEN
if [[ -n "$token" ]]; then
  auth_file="$(mktemp)"
  trap 'rm -f "$auth_file"' EXIT
  printf '//registry.frithuz.dev/:_authToken=%s\n' "$token" > "$auth_file"
  export PNPM_CONFIG_NPMRC_AUTH_FILE="$auth_file"
elif [[ ${GITHUB_ACTIONS:-} == true ]]; then
  # Fork PRs have no secrets. Keep the public defaults for the entire
  # disposable checkout so offline pipelines use the same metadata cache.
  echo "No pnpr token provided. Installing from npm and crates.io."
  pnpm config delete --location=project registries
fi

pnpm install --frozen-lockfile --ignore-scripts
