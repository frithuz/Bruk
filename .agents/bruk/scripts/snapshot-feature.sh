#!/usr/bin/env bash
# Capture the full candidate, including untracked files, without committing
# or changing the run's index. The publisher checks this same tree.
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE
branch=${BRUK_RUN_BRANCH:-}
[[ -n $branch && $branch != main && $(git symbolic-ref -q HEAD) == "refs/heads/$branch" ]] ||
  { echo "Expected the isolated Bruk run branch." >&2; exit 1; }
base=$(git rev-parse --verify HEAD)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export GIT_INDEX_FILE="$tmp/index"
git read-tree "$base"
git add -A
tree=$(git write-tree)

# Apply the same Codex configuration boundary as the PR checkout.
git diff --no-ext-diff --no-textconv --quiet "$base" "$tree" -- .codex .agents/mcp_config.toml &&
  [[ ! -L .codex && ! -e .codex/rules && ! -L .codex/rules ]] ||
  { echo "Review requires trusted Codex configuration." >&2; exit 1; }

jq -n '{issue:env.ISSUE, requirements:env.REQUIREMENTS, tests:env.TESTS}' > "$BRUK_OUTPUT_DIR/snapshot.json"
jq -n --arg base "$base" --arg head "$tree" \
  '{kind:"worktree", $base, $head}' > "$BRUK_OUTPUT_DIR/revision.json"
git diff --no-ext-diff --no-textconv --no-color --ignore-submodules=none \
  "$base" "$tree" -- > "$BRUK_OUTPUT_DIR/diff.txt"
test -s "$BRUK_OUTPUT_DIR/diff.txt"
printf '%s\n' "$base"
