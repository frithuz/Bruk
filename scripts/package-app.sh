#!/usr/bin/env bash
# Packages the standalone macOS app bundle, .nsh/out/Bruk.app, with the nsh CLI that
# scripts/nsh-cli.sh checks, then adds its Internet Access Policy, strips its executable and applies
# its icon. A first argument of --open launches the bundle afterwards; any other arguments go to
# `nsh package`.
#
#   bash scripts/package-app.sh          # pnpm package
#   bash scripts/package-app.sh --open   # pnpm package:run
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

open_app=false
if [[ "${1-}" == --open ]]; then
  open_app=true
  shift
fi

bash scripts/nsh-cli.sh package --target macos "$@"
# Before strip-macos-app.sh, which signs the bundle again with the policy in it.
bash scripts/add-internet-access-policy.sh ".nsh/out/Bruk.app"
bash scripts/strip-macos-app.sh ".nsh/out/Bruk.app"
bash scripts/apply-macos-icon.sh ".nsh/out/Bruk.app" "assets/Bruk.icon"
if [[ "$open_app" == true ]]; then
  open -n ".nsh/out/Bruk.app"
fi
