#!/usr/bin/env bats

load repo

setup() {
  setup_test_repo
  publisher="$scripts/../.agents/bruk/scripts/open-pull-request.sh"
  snapshot="$scripts/../.agents/bruk/scripts/snapshot-feature.sh"
  mkdir scripts
  cp "$scripts/lint-commit-trailers.sh" scripts/
  git add scripts
  git commit -qm "add trailer lint"
  export REMOTE="$BATS_TEST_TMPDIR/origin.git" RESULT="$BATS_TEST_TMPDIR/pr.json"
  git clone --bare --quiet . "$REMOTE"
  git remote add origin git@github.com:frithuz/Bruk.git
  export BRUK_RUN_BRANCH=agent/issue-42-run-1 MAJOR_APPROVAL=
  git switch -qc "$BRUK_RUN_BRANCH"
  echo changed > 'my file'
  export BRUK_OUTPUT_DIR="$BATS_TEST_TMPDIR/snapshot" BRUK_INPUT_DIR="$BATS_TEST_TMPDIR/snapshot"
  mkdir "$BRUK_OUTPUT_DIR"
  export ISSUE=BRUK-42 REQUIREMENTS='Show $(touch unexpected)' TESTS='paused_jobs'
  bash "$snapshot"
  export PR_REQUEST=$'OPEN_PR\nmy file\n\njobs: show paused jobs\n\nThe list hides paused jobs. Include them.\n\nVersion-Bump: Minor\nChangelog: Show paused jobs\nFixes: BRUK-42'

  # Route all Git transport to the local bare repo, and keep gh offline.
  export PATH="$BATS_TEST_TMPDIR:$PATH" GIT_SSH_VARIANT=ssh GIT_SSH="$BATS_TEST_TMPDIR/ssh"
  cat > "$GIT_SSH" <<'SH'
#!/usr/bin/env bash
case "${!#}" in
  git-upload-pack*) exec git-upload-pack "$REMOTE" ;;
  git-receive-pack*) [ -z "$FAIL_PUSH" ] && exec git-receive-pack "$REMOTE" ;;
esac
exit 1
SH
  cat > "$BATS_TEST_TMPDIR/gh" <<'SH'
#!/usr/bin/env bash
set -eu
[[ "$1 $3 $4" == 'pr --repo github.com/frithuz/Bruk' ]]
url=https://github.com/frithuz/Bruk/pull/5
case "$2" in
  list) if [ -f "$RESULT" ]; then jq -s . "$RESULT"; else echo '[]'; fi ;;
  create)
    [ ! -f "$RESULT" ]
    [[ "$5 $6 $7 $8 $9 ${11}" == "--head $BRUK_RUN_BRANCH --base main --title --body" ]]
    sha=$(git --git-dir="$REMOTE" rev-parse "$6")
    jq -n --arg url "$url" --arg branch "$6" --arg sha "$sha" --arg title "${10}" --arg body "${12}" \
      '{url:$url,state:"OPEN",isCrossRepository:false,baseRefName:"main",headRefName:$branch,headRefOid:$sha,title:$title,body:$body}' > "$RESULT"
    echo "$url" ;;
  view) [ "$5" = "$url" ] && cat "$RESULT" ;;
  *) exit 1 ;;
esac
SH
  chmod +x "$GIT_SSH" "$BATS_TEST_TMPDIR/gh"
}

publish() {
  run --separate-stderr bash "$publisher"
  echo "$stderr"
}

@test "the local review sees the whole worktree without changing the branch or index" {
  base=$(git rev-parse HEAD)
  echo staged >> scripts/lint-commit-trailers.sh
  git add scripts
  echo unstaged >> scripts/lint-commit-trailers.sh
  index=$(git write-tree)
  [ "$(bash "$snapshot")" = "$base" ]
  [ "$(git write-tree)" = "$index" ]
  [ "$(git rev-parse HEAD)" = "$base" ]
  [ ! -e unexpected ]
  jq -e '.issue==env.ISSUE and .requirements==env.REQUIREMENTS and .tests==env.TESTS' "$BRUK_OUTPUT_DIR/snapshot.json"
  tree=$(jq -er --arg base "$base" 'select(.base==$base and .kind=="worktree") | .head' "$BRUK_OUTPUT_DIR/revision.json")
  [ "$(git show "$tree:my file")" = changed ]
  for line in changed staged unstaged; do grep -qx "+$line" "$BRUK_OUTPUT_DIR/diff.txt"; done
  rm scripts/lint-commit-trailers.sh
  bash "$snapshot"
  grep -q '^deleted file mode' "$BRUK_OUTPUT_DIR/diff.txt"
  [ "$(git write-tree)" = "$index" ]
}

@test "the local review refuses another branch and changes to Codex settings" {
  run env BRUK_RUN_BRANCH=other bash "$snapshot"
  [ "$status" -ne 0 ]
  mkdir .codex
  touch .codex/config.toml
  run bash "$snapshot"
  [ "$status" -ne 0 ]
}

@test "a same-path edit after the last check cannot be committed or pushed" {
  base=$(git rev-parse HEAD)
  echo unverified > 'my file'
  publish
  [ "$status" -ne 0 ]
  [[ "$stderr" == *'sealed revision'* ]]
  [ "$(git rev-parse HEAD)" = "$base" ]
  [ ! -f "$RESULT" ]
}

@test "a commit hook cannot push a different tree" {
  printf '#!/bin/sh\necho unverified > "my file"\ngit add "my file"\n' > .git/hooks/pre-commit
  chmod +x .git/hooks/pre-commit
  publish
  [ "$status" -ne 0 ]
  [[ "$stderr" == *'sealed revision'* ]]
  [ -z "$(git --git-dir="$REMOTE" branch --list "$BRUK_RUN_BRANCH")" ]
  [ ! -f "$RESULT" ]
}

@test "publish uses the reviewed commit as the PR and verifies it on retry" {
  publish
  [ "$status" -eq 0 ]
  [ "$output" = https://github.com/frithuz/Bruk/pull/5 ]
  [ "$(jq -r '.title + "\n\n" + .body' "$RESULT")" = "$(git log -1 --format=%B)" ]
  [ "$(git log -1 --format=%B)" = "${PR_REQUEST#*$'\n\n'}" ]
  head=$(git rev-parse HEAD)
  jq '.body += "\n\nReviewer note"' "$RESULT" > "$RESULT.edited"
  mv "$RESULT.edited" "$RESULT"
  publish
  [ "$status" -eq 0 ]
  [ "$(git rev-parse HEAD)" = "$head" ]
  jq '.headRefOid = "another"' "$RESULT" > "$RESULT.bad"
  mv "$RESULT.bad" "$RESULT"
  publish
  [ "$status" -ne 0 ]
}

@test "publish stops before committing on an unsafe branch, unrelated files or an unapproved Major bump" {
  head=$(git rev-parse HEAD)
  BRUK_RUN_BRANCH=main publish
  [ "$status" -ne 0 ]
  touch unrelated
  publish
  [ "$status" -ne 0 ]
  mv unrelated "$BATS_TEST_TMPDIR/"
  export PR_REQUEST="${PR_REQUEST/Minor/Major}"
  publish
  [ "$status" -ne 0 ]
  [ "$(git rev-parse HEAD)" = "$head" ]
  [ ! -f "$RESULT" ]
  MAJOR_APPROVAL=approve publish
  [ "$status" -eq 0 ]
}

@test "a failed push cannot open a PR and a retry reuses the commit" {
  FAIL_PUSH=1 publish
  [ "$status" -ne 0 ]
  [ ! -f "$RESULT" ]
  head=$(git rev-parse HEAD)
  publish
  [ "$status" -eq 0 ]
  [ "$(git rev-parse HEAD)" = "$head" ]
}

@test "an internal change keeps only issue trailers and literal shell characters" {
  export PR_REQUEST=$'OPEN_PR\nmy file\n\ntests: cover paused jobs\n\nExercise $(touch unexpected) as a literal string.\n\nRef: BRUK-41\nFixes: BRUK-42'
  publish
  [ "$status" -eq 0 ]
  [ ! -e unexpected ]
  [ "$(jq -r .body "$RESULT")" = "$(git log -1 --format=%b)" ]
}

@test "a failed commit hook or invalid release trailers block a push" {
  printf '#!/bin/sh\nexit 1\n' > .git/hooks/pre-commit
  chmod +x .git/hooks/pre-commit
  publish
  [ "$status" -ne 0 ]
  chmod -x .git/hooks/pre-commit
  export PR_REQUEST="${PR_REQUEST/Changelog: Show paused jobs/Ref: BRUK-41}"
  publish
  [ "$status" -ne 0 ]
  [[ "$stderr" == *'Version-Bump trailer requires'* ]]
  [ ! -f "$RESULT" ]
  [ -z "$(git --git-dir="$REMOTE" branch --list "$BRUK_RUN_BRANCH")" ]
}
