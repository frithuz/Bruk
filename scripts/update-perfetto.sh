#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^v?[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
  echo "Usage: pnpm perfetto:update <version> (e.g. 60.0)" >&2
  exit 2
fi

# Perfetto publishes the skill on a separate Git ref for each CLI release.
# Resolve both in one operation so a missing ref leaves the pins alone.
version="${1#v}"
pnpm add -DwE --ignore-scripts \
  "perfetto@gh-release:google/perfetto@$version" \
  "perfetto-skill@github:google/perfetto#refs/ai-agent-tag/v$version&path:/plugins/perfetto"
