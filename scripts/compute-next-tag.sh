#!/usr/bin/env bash
set -euo pipefail

# Computes the next SemVer `vX.Y.Z` git tag for an explicit bump level
# (`major`, `minor`, or `patch`) from the release before `<target-ref>`
# (default: HEAD), as compute-previous-tag.sh finds it.
#
# When there's no release yet, bumps from `v0.0.0`:
#   patch -> v0.0.1
#   minor -> v0.1.0
#   major -> v1.0.0
#
# Usage:
#   scripts/compute-next-tag.sh <major|minor|patch> [<target-ref>]

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: $0 <major|minor|patch> [<target-ref>]" >&2
  exit 1
fi

bump="$1"
target_ref="${2:-HEAD}"

case "$bump" in
  major|minor|patch) ;;
  *)
    echo "error: invalid bump '${bump}' (expected major, minor, or patch)" >&2
    exit 1
    ;;
esac

# Bump from the previous release (compute-previous-tag.sh): the highest stable
# tag, or a prerelease's numbers while there's no stable tag.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
previous_tag="$(bash "${script_dir}/compute-previous-tag.sh" "$target_ref")"
latest="${previous_tag#v}"
latest="${latest%%-*}"
if [ -z "$latest" ]; then
  latest="0.0.0"
fi

IFS='.' read -r major minor patch <<< "$latest"
major=$((10#$major))
minor=$((10#$minor))
patch=$((10#$patch))

case "$bump" in
  major)
    major=$((major + 1))
    minor=0
    patch=0
    ;;
  minor)
    minor=$((minor + 1))
    patch=0
    ;;
  patch)
    patch=$((patch + 1))
    ;;
esac

printf 'v%d.%d.%d\n' "$major" "$minor" "$patch"
