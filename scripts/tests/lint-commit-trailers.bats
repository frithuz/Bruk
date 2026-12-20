#!/usr/bin/env bats

load repo

setup() {
  setup_test_repo
}

lint() {
  run --separate-stderr bash "$scripts/lint-commit-trailers.sh" "$@"
  echo "$output"
  echo "$stderr"
}

accept_commit() {
  test_commit "$1"
  lint
  [[ $status == 0 && $output == "Commit trailer lint passed (1 commit(s) checked)." ]]
}

reject_commit() {
  test_commit "$1"
  lint
  [[ $status == 1 && $stderr == *"error: commit $(git rev-parse --short HEAD)"* ]]
  [[ $stderr == *"$2"* ]]
}

@test "lint accepts a commit without trailers" {
  accept_commit $'chore: tidy\n\nJust a body.'
}

@test "lint accepts a bump with multiple changelog entries and a co-author" {
  accept_commit $'fix: something\n\nBody.\n\nVersion-Bump: Patch\nChangelog: Fixed something.\nChangelog: And another thing.\nCo-Authored-By: Someone <someone@example.com>'
}

@test "a bump requires a changelog" {
  reject_commit $'fix: something\n\nVersion-Bump: Patch' \
    "Version-Bump trailer requires at least one 'Changelog: <sentence>' trailer"
}

@test "a changelog requires a bump" {
  reject_commit $'fix: something\n\nChangelog: Fixed something.' \
    "Changelog trailer requires a 'Version-Bump: Major|Minor|Patch' trailer"
}

@test "lint rejects bump values outside Major, Minor and Patch" {
  reject_commit $'fix: something\n\nVersion-Bump: Huge\nChangelog: Fixed.' \
    "invalid Version-Bump value 'Huge'"
}

@test "both trailer keys require exact casing" {
  reject_commit $'fix: something\n\nversion-bump: Patch\nChangelog: Fixed.' \
    "trailer key must use exact casing 'Version-Bump:' (found 'version-bump:')"
  reject_commit $'fix: something\n\nVersion-Bump: Patch\nCHANGELOG: Fixed.' \
    "trailer key must use exact casing 'Changelog:' (found 'CHANGELOG:')"
}

@test "lint rejects more than one bump per commit" {
  reject_commit $'fix: something\n\nVersion-Bump: Patch\nVersion-Bump: Minor\nChangelog: Fixed.' \
    "at most one Version-Bump trailer is allowed per commit (found 2)"
}

@test "lint rejects an empty changelog" {
  reject_commit $'fix: something\n\nVersion-Bump: Patch\nChangelog:   ' \
    "Changelog trailer must not be empty"
}

@test "lint rejects trailers outside the final paragraph" {
  reject_commit $'fix: something\n\nVersion-Bump: Patch\nChangelog: Fixed.\n\nA closing paragraph.' \
    "Version-Bump line was not parsed as a git trailer"
}

@test "lint checks the whole range but excludes merge commits" {
  test_commit $'fix: good\n\nVersion-Bump: Patch\nChangelog: Fixed.'
  test_commit $'fix: bad\n\nVersion-Bump: Patch'
  local bad
  bad="$(git rev-parse HEAD)"
  git checkout -q -b side "$initial"
  test_commit "side work"
  git checkout -q main
  git merge -q --no-ff -m $'Merge side\n\nChangelog: not linted' side

  lint "$initial..HEAD"
  [[ $status == 1 && $stderr == *"error: commit ${bad:0:7} (fix: bad)"* ]]
  [[ "$(grep -c 'error: commit' <<< "$stderr")" == 1 ]]
  lint "$bad..HEAD"
  [[ $status == 0 && $output == *"(1 commit(s) checked)"* ]]
}

@test "lint accepts an empty range" {
  lint HEAD..HEAD
  [[ $status == 0 && $output == "No non-merge commits to lint in range: HEAD..HEAD" ]]
}
