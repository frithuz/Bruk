#!/usr/bin/env bash
# Runs cargo-nextest at the version pinned below. The first run downloads nextest's prebuilt
# binary into target/nextest and checks it against its SHA-256, so there's nothing to install.
# Takes what `cargo nextest` takes:
#
#   scripts/nextest.sh run -p factory-chat
#   scripts/nextest.sh list
#
# CI installs the same version in .github/actions/setup-rust/action.yml. To move to another
# version, change both (scripts/tests/test_nextest.py checks that they agree), taking the
# checksums from https://github.com/nextest-rs/nextest/releases.
set -euo pipefail

NEXTEST_VERSION="0.9.152"

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64 | Darwin-x86_64)
    target="universal-apple-darwin"
    sha256="2fadf57df4243e691f088ee3bff4f4ab9af16da0c95a1db84b5cb1685e098a76"
    ;;
  Linux-x86_64)
    target="x86_64-unknown-linux-musl"
    sha256="521c5f790ed07ee69d0a88403d9d86a8c8ab27977f12fc73f22aa4e7e14a0f71"
    ;;
  Linux-aarch64 | Linux-arm64)
    target="aarch64-unknown-linux-musl"
    sha256="f168dbfe9c9c3a4b247cf10d9c260f3dac90a1373f5c4b1bfd3b0b8ac8d77095"
    ;;
  *)
    echo "error: no prebuilt cargo-nextest is pinned for $(uname -s) $(uname -m)" >&2
    exit 1
    ;;
esac

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="$root/target/nextest/$NEXTEST_VERSION"
bin="$dir/cargo-nextest"

if [ ! -x "$bin" ]; then
  echo "Downloading cargo-nextest $NEXTEST_VERSION ($target)..." >&2
  mkdir -p "$dir"
  tmp="$(mktemp -d "$dir/download.XXXXXX")"
  trap 'rm -rf "$tmp"' EXIT
  archive="$tmp/cargo-nextest.tar.gz"
  url="https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-${target}.tar.gz"

  curl -fsSL "$url" -o "$archive"
  if command -v sha256sum >/dev/null 2>&1; then
    check=(sha256sum -c --quiet -)
  else
    check=(shasum -a 256 -c --quiet -)
  fi
  if ! printf '%s  %s\n' "$sha256" "$archive" | "${check[@]}" >&2; then
    echo "error: the cargo-nextest download does not match its pinned SHA-256" >&2
    exit 1
  fi

  tar -xzf "$archive" -C "$tmp" cargo-nextest
  chmod +x "$tmp/cargo-nextest"
  # A rename, so a run that starts meanwhile never finds a half-written binary.
  mv -f "$tmp/cargo-nextest" "$bin"
  rm -rf "$tmp"
  trap - EXIT
fi

exec "$bin" nextest "$@"
