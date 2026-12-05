#!/usr/bin/env bash
set -euo pipefail

# Prints the tag of the release before <target-ref> (default: HEAD): the highest
# stable `vX.Y.Z` tag reachable from it, or, while no stable tag is reachable,
# the highest prerelease `vX.Y.Z-<pre>` tag. Prints nothing when neither is.
#
# This is the one rule for the previous release. compute-next-tag.sh bumps its
# version, compute-release-bump.sh reads the `Version-Bump` trailers since it
# and sync-github-release.py checks the rolling draft against it, so all three
# mean the same release. A prerelease after a stable release doesn't count:
# the updater only offers stable releases (`releases/latest`), so the commits
# since the last stable one are all still unreleased.
#
# Usage:
#   scripts/compute-previous-tag.sh [<target-ref>]

if [ "$#" -gt 1 ]; then
  echo "usage: $0 [<target-ref>]" >&2
  exit 1
fi

target_ref="${1:-HEAD}"

# Highest version first; git compares the numbers as numbers (v0.10.0 above
# v0.9.0) and a prerelease's parts the same way (rc.10 above rc.2).
tags="$(git tag --merged "$target_ref" --list 'v[0-9]*' --sort=-version:refname)"

for pattern in '^v[0-9]+\.[0-9]+\.[0-9]+$' '^v[0-9]+\.[0-9]+\.[0-9]+-[0-9A-Za-z.-]+$'; do
  while IFS= read -r tag; do
    if [[ "$tag" =~ $pattern ]]; then
      printf '%s\n' "$tag"
      exit 0
    fi
  done <<< "$tags"
done
