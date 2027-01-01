#!/usr/bin/env bash
# The workflow passes a write token only on main. The sccache token can be
# read-only or absent even when we want to report the run.
set -euo pipefail

args=("$1" --full --offline --ignore-scripts)
token="$(printf '%s' "${PNPR_REPORT_TOKEN:-}" | tr -d '\r\n')"
unset PNPR_REPORT_TOKEN
if [[ -n "$token" ]]; then
  # Ubuntu's /bin/sh can drop the URL-shaped auth variable in a pnpm shim.
  auth_file="$(mktemp)"
  trap 'rm -f "$auth_file"' EXIT
  printf '//registry.frithuz.dev/:_authToken=%s\n' "$token" > "$auth_file"
  export PNPM_REMOTE_CACHE_ORG=frithuz
  args+=(--npmrc-auth-file "$auth_file" --report-to https://registry.frithuz.dev)
elif [[ ${REPORT_PIPELINES:-} == true ]]; then
  echo "::warning::PNPR_TOKEN is missing. Skipping pipeline reporting." >&2
fi

pnpm pipeline "${args[@]}"
