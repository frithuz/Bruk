#!/usr/bin/env bats

setup() {
  script="$BATS_TEST_DIRNAME/../sync-github-release.sh"
  export GH_FIXTURE="$BATS_TEST_TMPDIR" GH_TOKEN=test-token
  export TEST_JQ="$BATS_TEST_DIRNAME/../../node_modules/.bin/jq"
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY
  cd "$GH_FIXTURE"
  # Any direct jq invocation from the production command must fail.
  printf '#!/bin/sh\nexit 99\n' > jq
  chmod +x jq
  export PATH="$PWD:$BATS_TEST_DIRNAME/fixtures:$PATH"
  [[ "$(command -v gh)" == "$BATS_TEST_DIRNAME/fixtures/gh" ]]
  repo="$PWD/test repo"
  git init -q -b main "$repo"
  git -C "$repo" commit -qm first --allow-empty
  first="$(git -C "$repo" rev-parse HEAD)"
  git -C "$repo" commit -qm previous --allow-empty
  git -C "$repo" tag v0.1.0
  previous="$(git -C "$repo" rev-parse HEAD)"
  git -C "$repo" commit -qm $'added\n\nVersion-Bump: Minor\nChangelog: Something new.' --allow-empty
  target="$(git -C "$repo" rev-parse HEAD)"
  git -C "$repo" commit -qm docs --allow-empty
  draft v0.2.0 false "$target"
}

draft() {
  tag=$1
  printf '[{"id":10,"tag_name":"%s","draft":true,"prerelease":%s,"target_commitish":"%s"}]\n' "$tag" "$2" "$3" > releases
  printf '%s\n' "Bruk-$tag-macos-arm64.dmg"{,.sha256} \
    "Bruk-$tag-macos-arm64.cdx.json"{,.sha256} \
    "Bruk-${tag#v}-macos-aarch64.tar.gz"{,.sha256} \
    "bruk-verify-$tag-"{macos-arm64,linux-x86_64,linux-arm64}{,.sha256} \
    latest.json latest.json.sig > names
  "$TEST_JQ" -Rn '[inputs] | to_entries | map({id:(.key+1),name:.value,state:"uploaded",size:12})' < names > assets
}

check_draft() {
  local expected=$1 reason=$2
  echo "Expected needs_update=$expected ($reason)"
  printf 'existing=1\n' > output-file
  run bash "$script" check-draft --repo frithuz/Bruk --expected-tag "$tag" \
    --expected-version "${tag#v}" --repo-dir "$repo" --head HEAD --github-output output-file
  [ "$status" -eq 0 ]
  [[ "$output" == *"$reason"* ]]
  [[ "$(cat output-file)" == $'existing=1\nneeds_update='"$expected" ]]
}

@test "complete draft with an unrelated attachment and no newer bump stays current" {
  echo '[{"id":20,"name":"notes.txt","state":"uploaded","size":123}]' >> assets
  git -C "$repo" tag v0.2.0-rc.1 HEAD
  check_draft false skipping
}

@test "selection considers all pages, both flags and the tag class, and warns about duplicate drafts" {
  mv releases second-page
  cat > releases <<'JSON'
[
  {"id":9,"draft":true,"prerelease":false,"tag_name":"v0.1.2"},
  {"id":11,"draft":true,"prerelease":true,"tag_name":"v0.3.0-rc.1"},
  {"id":12,"draft":false,"prerelease":false,"tag_name":"v0.2.0"},
  {"id":13,"draft":true,"prerelease":false,"tag_name":"nightly"},
  {"id":14,"draft":true,"prerelease":false,"tag_name":"v0.2.0-rc.1"}
]
JSON
  cat second-page >> releases
  "$TEST_JQ" '.[:6], .[6:]' assets > pages
  mv pages assets
  check_draft false "::warning::Found 2 matching draft releases"
  draft v0.3.0-rc.1 true "$target"
  echo '[{"id":11,"draft":true,"prerelease":false,"tag_name":"v0.2.0"}]' >> releases
  check_draft false skipping
  tag=v0.3.0-rc.2
  check_draft true 'will move from v0.3.0-rc.1 to v0.3.0-rc.2'
  echo '[]' > releases
  check_draft true 'No draft release exists yet'
}

@test "every required manifest, SBOM, archive, DMG, verifier and checksum must be present" {
  mv assets original
  while IFS= read -r name; do
    "$TEST_JQ" --arg name "$name" 'map(select(.name != $name))' original > assets
    check_draft true "missing required asset(s) ($name)"
  done < names
}

@test "a starter, empty or malformed upload is incomplete" {
  mv assets original
  for change in '.[12].state = "starter"' '.[12].size = 0' '.[12].size = "1"' 'del(.[12].size)'; do
    echo "$change"
    "$TEST_JQ" "$change" original > assets
    check_draft true "missing required asset(s) (latest.json)"
  done
}

@test "old DMG, SBOM, archive or verifier assets on later pages force a rebuild" {
  mv assets original
  for name in Bruk-v0.1.9-macos-arm64.{dmg,cdx.json,cdx.json.sha256} \
              Bruk-0.1.9-macos-aarch64.tar.gz.sha256 \
              bruk-verify-v0.2.0-rc.1-{macos-arm64,linux-arm64,linux-x86_64}{,.sha256}; do
    cp original assets
    printf '[{"id":24,"name":"%s","state":"uploaded","size":33}]\n' "$name" >> assets
    check_draft true "stale versioned asset(s) ($name)"
  done
}

@test "target must be pinned, reachable, at or after the last release and include every bump" {
  draft "$tag" false main
  check_draft true 'is not a pinned commit SHA'
  draft "$tag" false aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
  check_draft true 'is not an ancestor of HEAD'
  draft "$tag" false "$first"
  check_draft true 'predates latest tag v0.1.0'
  draft "$tag" false "$previous"
  check_draft true 'New Version-Bump commit(s)'
  git -C "$repo" checkout -qb side "$previous"
  git -C "$repo" commit -qm side --allow-empty
  draft "$tag" false "$target"
  check_draft true 'is not an ancestor of HEAD'
}

@test "no token builds a draft without contacting GitHub" {
  unset GH_TOKEN
  check_draft true 'GH_TOKEN is not set'
  [ ! -e requests ]
}

@test "a failed release or asset page cannot leave a successful decision" {
  for pages in releases assets; do
    run env FAIL_PAGE="$pages" bash "$script" check-draft --repo frithuz/Bruk --expected-tag "$tag" \
      --expected-version "${tag#v}" --repo-dir "$repo" --github-output output-file
    [ "$status" -ne 0 ]
    [[ "$output" == *"page failed"* ]]
    [ ! -e output-file ]
  done
}
