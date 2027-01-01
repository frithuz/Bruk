#!/usr/bin/env bats

@test "the Perfetto CLI and skill are pinned to the same published release" {
  cd "$BATS_TEST_DIRNAME/../.."
  local tag
  tag="$(jq -er .version node_modules/perfetto-skill/.codex-plugin/plugin.json)"
  [[ "$tag" =~ ^v[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]
  jq -e --arg tag "$tag" '
    .devDependencies |
    .perfetto == ("gh-release:google/perfetto@" + ($tag | ltrimstr("v"))) and
    .["perfetto-skill"] == ("github:google/perfetto#refs/ai-agent-tag/" + $tag + "&path:/plugins/perfetto")
  ' package.json
  [ -s node_modules/perfetto-skill/skills/perfetto/SKILL.md ]
}

@test "perfetto:update resolves both pins together and propagates install failures" {
  local updater="$BATS_TEST_DIRNAME/../update-perfetto.sh"
  cd "$BATS_TEST_TMPDIR"
  export PATH="$PWD:$PATH"
  cat > pnpm <<'SH'
#!/bin/bash
printf '%s\n' "$@" > arguments
exit 17
SH
  chmod +x pnpm

  for version in v61.0 61.0; do
    run bash "$updater" "$version"
    [ "$status" -eq 17 ]
    diff -u - arguments <<'ARGS'
add
-DwE
--ignore-scripts
perfetto@gh-release:google/perfetto@61.0
perfetto-skill@github:google/perfetto#refs/ai-agent-tag/v61.0&path:/plugins/perfetto
ARGS
  done
}

@test "perfetto:update requires an exact release" {
  local updater="$BATS_TEST_DIRNAME/../update-perfetto.sh"
  cd "$BATS_TEST_TMPDIR"
  run bash "$updater"
  [ "$status" -eq 2 ]
  run bash "$updater" latest
  [ "$status" -eq 2 ]
  run bash "$updater" 61.0 62.0
  [ "$status" -eq 2 ]
}
