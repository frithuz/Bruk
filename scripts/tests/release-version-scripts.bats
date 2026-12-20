#!/usr/bin/env bats

load repo

setup() {
  setup_test_repo
}

compute() {
  local script=$1
  shift
  run --separate-stderr bash "$scripts/compute-$script.sh" "$@"
  echo "compute-$script $* returned $status"
  echo "$output"
  echo "$stderr"
}

expect_result() {
  local script=$1 expected=$2
  shift 2
  compute "$script" "$@"
  [[ $status == 0 && $output == "$expected" ]]
}

tag_side_branch() {
  git tag v0.1.0
  git checkout -q -b side
  test_commit side
  git tag v5.0.0
  git checkout -q main
}

@test "previous tag is empty before any version tag" {
  expect_result previous-tag ""
  git tag release-1.0.0
  expect_result previous-tag ""
}

@test "previous tag prefers the highest stable number even on an earlier commit" {
  git tag v0.10.0
  test_commit later
  for tag in v0.9.0 v0.2.5 v1 v9.9.9.9; do git tag "$tag"; done
  expect_result previous-tag v0.10.0
}

@test "previous tag ignores prereleases newer than a stable version" {
  git tag v1.0.0
  test_commit candidate
  git tag v1.1.0-rc.1
  expect_result previous-tag v1.0.0
}

@test "previous tag uses the highest prerelease when no stable version exists" {
  for tag in v1.0.0-rc.2 v1.0.0-rc.10 v0.9.0-beta.1; do git tag "$tag"; done
  expect_result previous-tag v1.0.0-rc.10
}

@test "previous tag follows reachability from HEAD, another branch or a commit" {
  tag_side_branch
  expect_result previous-tag v0.1.0
  expect_result previous-tag v5.0.0 side
  expect_result previous-tag v0.1.0 "$initial"
}

@test "previous tag rejects unknown refs" {
  compute previous-tag no-such-ref
  [[ $status != 0 && -z $output && $stderr == *no-such-ref* ]]
}

@test "next tag bumps from zero without any tags" {
  expect_result next-tag v0.0.1 patch
  expect_result next-tag v0.1.0 minor
  expect_result next-tag v1.0.0 major
}

@test "next tag bumps the highest numeric version" {
  for tag in v0.2.5 v0.10.0 v0.9.0; do git tag "$tag"; done
  expect_result next-tag v0.10.1 patch
  expect_result next-tag v0.11.0 minor
  expect_result next-tag v1.0.0 major
}

@test "next tag ignores malformed versions" {
  for tag in v0.3.0 v1 v1.2 v9.9.9.9 release-5.0.0 v2.0.0-; do git tag "$tag"; done
  expect_result next-tag v0.3.1 patch
}

@test "next tag prefers stable versions over newer prereleases" {
  git tag v1.0.0
  git tag v2.0.0-rc.1
  expect_result next-tag v1.0.1 patch
}

@test "next tag uses a prerelease when no stable version exists" {
  git tag v1.0.0-rc.1
  expect_result next-tag v1.0.1 patch
  expect_result next-tag v1.1.0 minor
}

@test "next tag follows reachability from HEAD, another branch or a commit" {
  tag_side_branch
  expect_result next-tag v0.1.1 patch
  expect_result next-tag v5.0.1 patch side
  expect_result next-tag v0.1.1 patch "$initial"
}

@test "next tag rejects invalid bump names and argument counts" {
  for bump in Patch huge; do
    compute next-tag "$bump"
    [[ $status == 1 && -z $output && $stderr == "error: invalid bump '$bump'"* ]]
  done
  compute next-tag
  [[ $status == 1 && -z $output && $stderr == usage:* ]]
  compute next-tag patch HEAD extra
  [[ $status == 1 && -z $output && $stderr == usage:* ]]
}

bump_commit() {
  test_commit "$1"$'\n\nVersion-Bump: '"$2"$'\nChangelog: '"$1."
}

@test "commits without trailers produce no release bump" {
  test_commit "chore: tidy"
  expect_result release-bump none
}

@test "the highest unreleased bump wins" {
  bump_commit "fix one" Patch
  expect_result release-bump patch
  bump_commit "add one" Minor
  bump_commit "fix two" Patch
  expect_result release-bump minor
  bump_commit "break one" Major
  expect_result release-bump major HEAD
}

@test "bumps up to the last stable tag are already released" {
  bump_commit "break one" Major
  git tag v1.0.0
  expect_result release-bump none
  bump_commit "fix one" Patch
  expect_result release-bump patch
}

@test "a prerelease after a stable tag leaves its bumps unreleased" {
  git tag v1.0.0
  bump_commit "add one" Minor
  git tag v1.1.0-rc.1
  bump_commit "fix one" Patch
  expect_result release-bump minor
  expect_result next-tag v1.1.0 minor
}

@test "before the first stable tag a prerelease counts as released" {
  bump_commit "break one" Major
  git tag v1.0.0-rc.1
  expect_result release-bump none
  bump_commit "fix one" Patch
  expect_result release-bump patch
}

@test "an explicit release range controls which bumps count" {
  bump_commit "add one" Minor
  local first
  first="$(git rev-parse HEAD)"
  git tag v0.1.0
  bump_commit "fix one" Patch
  expect_result release-bump minor "$initial..HEAD"
  expect_result release-bump patch "$first..HEAD"
}

@test "release bump trims trailer values" {
  test_commit $'fix\n\nVersion-Bump:   Minor  \nChangelog: Fixed.'
  expect_result release-bump minor
}

@test "release bump reports the invalid value" {
  bump_commit "fix one" patch
  compute release-bump
  [[ $status == 1 && -z $output && $stderr == *"invalid Version-Bump trailer value 'patch'"* ]]
}
