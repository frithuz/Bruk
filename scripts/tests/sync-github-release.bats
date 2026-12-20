#!/usr/bin/env bats
# Exercise the production CLI with fixtures/gh ahead of any installed gh.
BATS_TEST_TIMEOUT="${BATS_TEST_TIMEOUT:-60}"

setup() {
  script="$BATS_TEST_DIRNAME/../sync-github-release.sh"
  unset GH_HOST GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN
  unset FAIL_PAGE FAIL_READ READ_FAILURES FAIL_DELETE FAIL_UPLOAD FAIL_STATUS PERMANENT
  unset UPLOAD_REPO MISSING_UPLOAD_URL RETRY_AFTER LOSE_CREATE_RESPONSE LOSE_UPLOAD MOVE_DRAFT
  export GH_FIXTURE="$BATS_TEST_TMPDIR/release test" GH_TOKEN=test-token
  export GH_CONFIG_DIR="$GH_FIXTURE/gh-config"
  mkdir -p "$GH_FIXTURE"
  export TEST_JQ="$BATS_TEST_DIRNAME/../../node_modules/.bin/jq"
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_OBJECT_DIRECTORY
  cd "$GH_FIXTURE"
  # Any direct jq invocation from the production command must fail.
  printf '#!/bin/sh\nexit 99\n' > jq
  printf '#!/bin/sh\necho "$1" >> "$GH_FIXTURE/delays"\n' > sleep
  chmod +x jq sleep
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
  draft "$tag" false "$first"
  check_draft true 'predates latest tag v0.1.0'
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
  tag=v0.3.0
  check_draft true 'will move from v0.2.0 to v0.3.0'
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

@test "transient reads restart with bounded Retry-After or exponential backoff" {
  export READ_FAILURES=2
  for row in '503 7 7 7' '429 0 1 1' '500 600 60 60' '504 soon 2 4'; do
    echo "$row"
    read -r FAIL_READ RETRY_AFTER first_delay second_delay <<< "$row"
    export FAIL_READ RETRY_AFTER
    : > reads
    : > delays
    check_draft false skipping
    [ "$(wc -l < reads)" -eq 3 ]
    [ "$(cat delays)" = "$first_delay"$'\n'"$second_delay" ]
  done
}

@test "auth errors fail immediately while gateway and network failures stop after three attempts" {
  for fault in 401 502 network; do
    echo "$fault"
    : > reads
    : > delays
    run env FAIL_READ="$fault" READ_FAILURES=5 bash "$script" check-draft --repo frithuz/Bruk \
      --expected-tag "$tag" --expected-version "${tag#v}" --github-output output-file
    [ "$status" -ne 0 ]
    [ ! -e output-file ]
    if [[ "$fault" == 401 ]]; then
      [ "$(wc -l < reads)" -eq 1 ]
      [ ! -s delays ]
      [[ "$output" == *'HTTP 401'* ]]
    else
      [ "$(wc -l < reads)" -eq 3 ]
      [ "$(cat delays)" = $'2\n4' ]
      [[ "$output" == *'after 3 attempts'* ]]
      if [[ "$fault" == network ]]; then
        [[ "$output" == *'connection refused'* ]]
      else
        [[ "$output" == *'HTTP 502'* ]]
      fi
    fi
  done
}

payload() {
  mkdir -p 'release files' 'expected uploads'
  sync_args=(sync --repo frithuz/Bruk --tag "$tag" --target "$target")
  while IFS= read -r name; do
    path="release files/$name"
    if [[ "$name" == *.sha256 ]]; then
      if command -v sha256sum >/dev/null; then
        (cd 'release files' && sha256sum "${name%.sha256}" > "$name")
      else
        (cd 'release files' && shasum -a 256 "${name%.sha256}" > "$name")
      fi
    else
      printf 'payload: %s\n' "$name" > "$path"
    fi
    cp "$path" "expected uploads/$name"
    sync_args+=(--asset "$path")
  done < names
}

@test "sync validates mode, token, target, required names, content and checksums before GitHub" {
  payload
  run bash "$script" "${sync_args[@]}" --mode publish
  [ "$status" -ne 0 ]
  [[ "$output" == *'invalid --mode'* ]]
  run env -u GH_TOKEN bash "$script" "${sync_args[@]}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'GH_TOKEN (RELEASE_TOKEN) is required'* ]]
  run bash "$script" "${sync_args[@]}" --mode draft --tag 1.2.3-rc.1
  [ "$status" -ne 0 ]
  [[ "$output" == *'invalid --tag'* ]]
  run bash "$script" "${sync_args[@]}" --mode draft --target main
  [ "$status" -ne 0 ]
  run bash "$script" "${sync_args[@]}" --mode draft --asset "release files/latest.json"
  [ "$status" -ne 0 ]
  run bash "$script" "${sync_args[@]:0:33}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'missing required asset: latest.json.sig'* ]]
  run bash "$script" "${sync_args[@]}" --mode draft --asset names
  [ "$status" -ne 0 ]
  checksum="release files/bruk-verify-$tag-linux-arm64.sha256"
  sed 's/linux-arm64/linux-x86_64/' "$checksum" > wrong
  mv wrong "$checksum"
  run bash "$script" "${sync_args[@]}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'checksum mismatch'* ]]
  payload
  echo tampered >> "release files/Bruk-$tag-macos-arm64.cdx.json"
  run bash "$script" "${sync_args[@]}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'checksum mismatch'* ]]
  : > "release files/latest.json.sig"
  run bash "$script" "${sync_args[@]}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'missing or empty asset'* ]]
  rm "release files/Bruk-${tag#v}-macos-aarch64.tar.gz"
  run bash "$script" "${sync_args[@]}" --mode draft
  [ "$status" -ne 0 ]
  [[ "$output" == *'missing or empty asset:'*tar.gz* ]]
  [ ! -e requests ]
}

@test "creating a draft generates notes and uploads all files with the correct types" {
  payload
  export UPLOAD_REPO=Frithuz/bruk
  echo '[]' > releases
  bash "$script" "${sync_args[@]}" --mode draft
  "$TEST_JQ" -e --arg tag "$tag" --arg sha "$target" '
    . == {draft:true,prerelease:false,name:$tag,tag_name:$tag,target_commitish:$sha,generate_release_notes:true}
  ' payloads
  [ "$(wc -l < payloads)" -eq 1 ]
  [ "$(wc -l < uploads)" -eq 14 ]
  cut -d ' ' -f1 uploads | diff -u names -
  grep -Fx 'latest.json Content-Type: application/json' uploads
  grep -Fx 'latest.json.sig Content-Type: text/plain; charset=utf-8' uploads
  grep -Fx "bruk-verify-$tag-linux-arm64 Content-Type: application/octet-stream" uploads
  grep -Fx "Bruk-${tag#v}-macos-aarch64.tar.gz Content-Type: application/octet-stream" uploads
  grep -Fx "Bruk-$tag-macos-arm64.dmg.sha256 Content-Type: text/plain; charset=utf-8" uploads
  check_draft false skipping
}

@test "new drafts generate notes for a blank or absent file and preserve curated Markdown" {
  payload
  printf '  \n\t\n' > blank
  printf '## Fixes\n\nUse {owner} and "quotes".\n' > curated
  for notes in absent blank curated; do
    echo "$notes"
    echo '[]' > releases
    : > payloads
    bash "$script" "${sync_args[@]}" --mode draft --notes-file "$notes"
    [ "$(wc -l < payloads)" -eq 1 ]
    if [[ "$notes" == curated ]]; then
      "$TEST_JQ" -e --rawfile body curated '.body == $body and (has("generate_release_notes") | not)' payloads
    else
      "$TEST_JQ" -e '.generate_release_notes and (has("body") | not)' payloads
    fi
  done
}

@test "losing the create response reconciles the existing draft instead of creating a duplicate" {
  payload
  echo '[]' > releases
  export LOSE_CREATE_RESPONSE=true
  bash "$script" "${sync_args[@]}" --mode draft
  [ "$(grep -cx 'POST repos/frithuz/Bruk/releases' requests)" -eq 1 ]
  [ "$(grep -cx 'PATCH repos/frithuz/Bruk/releases/10' requests)" -eq 1 ]
  "$TEST_JQ" -e 'length == 1 and .[0].draft' releases
}

@test "updating a prerelease uses its own draft and retains its existing notes" {
  draft v2.0.0-rc.2 true "$target"
  payload
  cat > releases <<JSON
[
  {"id":11,"draft":true,"prerelease":false,"tag_name":"v1.1.0","target_commitish":"$target"},
  {"id":10,"draft":true,"prerelease":true,"tag_name":"v2.0.0-rc.1","target_commitish":"$previous","body":"curated"}
]
JSON
  echo '[]' > assets
  printf '\n ' > blank
  bash "$script" "${sync_args[@]}" --mode draft --notes-file blank
  [ "$(wc -l < payloads)" -eq 1 ]
  "$TEST_JQ" -e --arg tag "$tag" --arg sha "$target" '
    . == {tag_name:$tag,name:$tag,draft:true,prerelease:true,target_commitish:$sha}
  ' payloads
  "$TEST_JQ" -e '
    any(.id == 10 and .body == "curated") and any(.id == 11 and .tag_name == "v1.1.0")
  ' releases
}

@test "a missing or mismatched upload URL cannot delete or upload anything" {
  payload
  for fault in UPLOAD_REPO=another/repo MISSING_UPLOAD_URL=true; do
    echo "$fault"
    run env "$fault" bash "$script" "${sync_args[@]}" --mode draft
    [ "$status" -ne 0 ]
    [[ "$output" == *'unexpected upload_url'* ]]
    [ "$(grep -c '^DELETE ' requests)" -eq 0 ]
    [ ! -e uploads ]
  done
}

@test "failure before the first replacement keeps a same-tag refresh eligible" {
  git -C "$repo" commit -qm $'more changes\n\nVersion-Bump: Minor' --allow-empty
  target="$(git -C "$repo" rev-parse HEAD)"
  payload
  for fault in FAIL_PAGE=assets FAIL_DELETE=true; do
    echo "$fault"
    run env "$fault" bash "$script" "${sync_args[@]}" --mode draft
    [ "$status" -ne 0 ]
    [[ "$output" == *'page failed'* || "$output" == *'delete failed'* ]]
    [ ! -e payloads ]
    [ ! -e uploads ]
    check_draft true 'New Version-Bump commit(s)'
  done
}

@test "publish moves the draft, replaces stale assets and preserves exact curated notes" {
  payload
  printf '## Fixes\n\nA note with "quotes"\n' > 'notes file'
  printf '[{"id":10,"draft":true,"prerelease":false,"tag_name":"v0.1.1","target_commitish":"%s"}]\n' "$previous" > releases
  echo '[{"id":11,"draft":false,"prerelease":false,"tag_name":"v0.1.9"}]' >> releases
  echo '[{"id":41,"state":"starter","name":"unfinished"}]' > assets
  echo '[{"id":42,"name":"obsolete"}]' >> assets
  bash "$script" "${sync_args[@]}" --mode publish-rolling --notes-file 'notes file'
  "$TEST_JQ" -se --rawfile notes 'notes file' --arg sha "$target" '
    .[0].draft and .[0].body == $notes and .[0].target_commitish == $sha and
    .[0].tag_name == "v0.2.0" and .[1] == {draft:false, make_latest:"true"}
  ' payloads
  base=repos/frithuz/Bruk/releases
  {
    echo "GET $base?per_page=100"
    echo "GET $base/10"
    echo "GET $base/10/assets?per_page=100"
    echo "DELETE $base/assets/41"
    echo "DELETE $base/assets/42"
    echo "PATCH $base/10"
    while IFS= read -r name; do
      echo "POST https://uploads.github.com/$base/10/assets?name=$name"
    done < names
    echo "GET $base/10/assets?per_page=100"
    echo "GET $base?per_page=100"
    echo "PATCH $base/10"
  } > expected
  diff -u expected requests
}

@test "an interrupted upload cleans only its starter and retries with the advertised delay" {
  payload
  echo '[]' > assets
  export FAIL_UPLOAD=latest.json RETRY_AFTER=7
  bash "$script" "${sync_args[@]}" --mode publish-rolling
  [ "$(cat delays)" = 7 ]
  [ "$(grep -c '^DELETE ' requests)" -eq 1 ]
  [ "$(grep -c '^latest.json ' uploads)" -eq 2 ]
  "$TEST_JQ" -e 'length == 14 and all(.state == "uploaded")' assets
}

@test "an already_exists error, dropped connection or starter response retries only that file" {
  payload
  export FAIL_UPLOAD=latest.json
  for fault in 422 network 201; do
    echo "upload failure $fault"
    echo '[]' > assets
    : > uploads
    : > requests
    rm -f failed
    FAIL_STATUS="$fault" bash "$script" "${sync_args[@]}" --mode draft
    [ "$(grep -c '^DELETE ' requests)" -eq 1 ]
    grep -Fx 'DELETE repos/frithuz/Bruk/releases/assets/62' requests
    awk '{print} $0 == "latest.json" {print}' names > expected
    cut -d ' ' -f1 uploads | diff -u expected -
    "$TEST_JQ" -e --argjson expected "$(wc -c < 'expected uploads/latest.json')" '
      length == 14 and all(.state == "uploaded") and any(.name == "latest.json" and .size == $expected)
    ' assets
  done
}

@test "a persistent upload failure is bounded and never publishes" {
  payload
  echo '[]' > assets
  export FAIL_UPLOAD="Bruk-$tag-macos-arm64.dmg" PERMANENT=true
  run bash "$script" "${sync_args[@]}" --mode publish-rolling
  [ "$status" -ne 0 ]
  [ "$(wc -l < uploads)" -eq 3 ]
  [ "$(cat delays)" = $'2\n4' ]
  [ "$(cat assets)" = '[]' ]
  [ "$(wc -l < payloads)" -eq 1 ]
}

@test "a permanent upload error removes the stranded starter without retrying or publishing" {
  payload
  echo '[]' > assets
  export FAIL_UPLOAD="Bruk-$tag-macos-arm64.dmg.sha256" FAIL_STATUS=403
  run bash "$script" "${sync_args[@]}" --mode publish-rolling
  [ "$status" -ne 0 ]
  [[ "$output" == *'could not upload'* ]]
  [ ! -e delays ]
  [ "$(wc -l < uploads)" -eq 2 ]
  [ "$(wc -l < payloads)" -eq 1 ]
  "$TEST_JQ" -e --arg name "Bruk-$tag-macos-arm64.dmg" 'length == 1 and .[0].name == $name' assets
}

@test "publication requires a complete remote inventory even after successful uploads" {
  payload
  echo '[]' > assets
  export LOSE_UPLOAD=latest.json.sig
  run bash "$script" "${sync_args[@]}" --mode publish-rolling
  [ "$status" -ne 0 ]
  [[ "$output" == *'incomplete release'* ]]
  [ "$(wc -l < payloads)" -eq 1 ]
}

@test "publication stops when another process changes the draft during uploads" {
  payload
  echo '[]' > assets
  run env MOVE_DRAFT=latest.json.sig bash "$script" "${sync_args[@]}" --mode publish-rolling
  [ "$status" -ne 0 ]
  [[ "$output" == *'rolling draft changed'* ]]
  [ "$(wc -l < payloads)" -eq 1 ]
  "$TEST_JQ" -e '.[0].draft' releases
}

check_latest() {
  echo "Publishing $1, expecting make_latest=$2"
  draft "$1" false "$target"
  payload
  if [[ "$3" == existing ]]; then
    cat published >> releases
    echo '[]' > assets
  else
    cp published releases
  fi
  : > payloads
  bash "$script" "${sync_args[@]}" --mode publish-rolling
  "$TEST_JQ" -se --arg latest "$2" '
    length == 2 and .[0].draft and .[1] == {draft:false, make_latest:$latest}
  ' payloads
}

@test "only stable releases with no newer published stable tag can become latest" {
  cat > published <<'JSON'
[
  {"id":9,"draft":true,"prerelease":false,"tag_name":"v2.5.0"},
  {"id":11,"draft":false,"prerelease":false,"tag_name":"v1.2.0"},
  {"id":12,"draft":false,"prerelease":true,"tag_name":"v3.0.0-rc.1"},
  {"id":13,"draft":true,"prerelease":false,"tag_name":"nightly"},
  {"id":14,"draft":false,"prerelease":false,"tag_name":"build"}
]
JSON
  check_latest v1.10.0 true existing
  check_latest v1.2.0 true existing
  check_latest v1.1.9 false existing
  check_latest v3.0.0-rc.2 false new
  echo '[]' > published
  check_latest v0.1.0 true new
  check_latest v0.1.0-rc.1 false new
}
