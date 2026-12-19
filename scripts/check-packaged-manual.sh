#!/usr/bin/env bash
# Local, interactive part of the packaged manual check. Run under pnpm exec
# after packaging. The release job runs the stdio checks on their own.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd -P)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
bundle="Bruk Dev.app"
ditto "$root/.nsh/out/$bundle" "$scratch/$bundle"
BRUK_TEST_EXE="$(bash "$root/scripts/bundle.sh" verify dev "$scratch/$bundle")"
export BRUK_TEST_EXE
cd "$scratch"
scratch="$(pwd -P)"
mkdir desktop client
app="$BRUK_TEST_EXE"
export BRUK_TEST_ROOT="$root"
# Deny IPv4 and IPv6, including loopback, but keep local macOS IPC.
export BRUK_TEST_PROFILE='(version 1) (allow default) (deny network* (local ip) (remote ip))
    (deny file-read* (subpath (param "CHECKOUT")))'
echo "Testing $app"
echo "Open Documentation, search intake settings and browse Modules › Agent providers."
echo "Compare Retry Step and automatic retries. Copy the example and paste the section reference."
echo "Close and reopen just Documentation, then quit this copy of Bruk to run the stdio checks."
env -u BRUK_HOME HOME="$scratch/desktop" CFFIXED_USER_HOME="$scratch/desktop" \
    sandbox-exec -D "CHECKOUT=$root" -p "$BRUK_TEST_PROFILE" "$app"
# Keep Cargo in the test driver's environment. Only the process under
# test needs the disposable home and network denial.
cat > offline <<'SH'
#!/bin/sh
dir="$(dirname "$0")"
exec env HOME="$dir/client" CFFIXED_USER_HOME="$dir/client" \
    sandbox-exec -D "CHECKOUT=$BRUK_TEST_ROOT" -p "$BRUK_TEST_PROFILE" "$BRUK_TEST_EXE" "$@"
SH
chmod +x offline
python3 "$root/scripts/check-mcp.py" "$scratch/offline" "${1:-0.0.0}"
