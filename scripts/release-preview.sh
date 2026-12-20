#!/usr/bin/env bash
# Previews the next release version and its git-cliff changelog from the Version-Bump trailers of
# the commits since the last release (pnpm -C scripts release:preview).
set -euo pipefail

if ! command -v git-cliff >/dev/null 2>&1; then
  echo "error: git-cliff not found. Run \`pnpm install\`, then \`pnpm -C scripts release:preview\`." >&2
  exit 1
fi

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

bump="$(bash scripts/compute-release-bump.sh HEAD)"
echo "Next bump: ${bump}"
if [[ "$bump" == none ]]; then
  echo "No commits with Version-Bump trailers since the last tag."
  exit 0
fi
next_tag="$(bash scripts/compute-next-tag.sh "$bump" HEAD)"
echo "Next tag:  ${next_tag}"
echo ""
git-cliff --unreleased --tag "$next_tag"
