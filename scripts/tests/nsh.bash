# Only the fixture's nsh binaries may run. The one on PATH advertises a valid
# version so a fallback would mask a missing local installation.
setup_nsh_checkout() {
  bats_require_minimum_version 1.5.0
  local root="$BATS_TEST_DIRNAME/../.."
  mkdir "$BATS_TEST_TMPDIR/nsh checkout"
  cd "$BATS_TEST_TMPDIR/nsh checkout"
  mkdir -p scripts node_modules/.bin tools
  cp "$root"/{build-channel,channels.json,nsh.json} .
  cp "$root"/scripts/{channel,nsh,nsh-cli}.sh scripts/
  ln -s "$root/node_modules/.bin/jq" node_modules/.bin/jq
  cat > Cargo.lock <<'EOF'
version = 4
# the app's lock

[[package]]
name = "nsh-cli"
version = "9.9.9"

[[package]]
name = "nsh-core"
version = "0.6.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
EOF
  cat > tools/nsh <<'SH'
#!/bin/bash
touch fallback
echo "nsh 0.6.1"
SH
  chmod +x tools/nsh
  unset NSH_BIN FAKE_NSH_EXIT FAKE_NSH_VERSION
  export PATH="$PWD/tools:/usr/bin:/bin"
}

install_nsh() {
  export FAKE_NSH_VERSION="$1"
  cat > node_modules/.bin/nsh <<'SH'
#!/bin/bash
set -eu
if [[ "$1" == --version ]]; then
  touch version-check
  echo "$FAKE_NSH_VERSION"
  exit 0
fi
printf '<%s>\n' "$@" > arguments
echo "licenses of: $BRUK_LICENSES_APP_MANIFEST"
cat "${BRUK_LICENSES_APP_MANIFEST%/rust-macos/Cargo.toml}/Cargo.lock"
exit "${FAKE_NSH_EXIT:-0}"
SH
  chmod +x node_modules/.bin/nsh
}
