#!/usr/bin/env bash
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE
export GH_PROMPT_DISABLED=1 GIT_TERMINAL_PROMPT=0
repo=github.com/frithuz/Bruk
branch=${BRUK_RUN_BRANCH:-}

fail() { echo "$1" >&2; exit 1; }

[[ -n $branch && $branch != main && $(git symbolic-ref -q HEAD) == "refs/heads/$branch" ]] ||
  fail "Publication requires the isolated Bruk run branch."
for remote in "$(git remote get-url --all origin)" "$(git remote get-url --push --all origin)"; do
  [[ $remote =~ ^(git@github\.com:|https://github\.com/)frithuz/Bruk(\.git)?$ ]] ||
    fail "Expected a single frithuz/Bruk origin."
done

# The agent supplies the reviewed paths followed by the commit message.
files=()
{
  IFS= read -r action
  while IFS= read -r path && [[ -n $path ]]; do files+=("$path"); done
  message=$(git stripspace)
} <<< "${PR_REQUEST//$'\r'/}"
unset PR_REQUEST
[[ $action == OPEN_PR && ${#files[@]} -gt 0 && -n $message ]] || fail "Incomplete PR request."
if grep -Eq '^Version-Bump:[[:space:]]*Major' <<< "$message"; then
  [[ ${MAJOR_APPROVAL:-} == approve ]] || fail "A Major bump requires approval."
fi

# On retry, reuse the matching commit after a push or GitHub failure.
base=HEAD
if [[ -z $(git status --porcelain) ]]; then
  [[ $(git log -1 --format=%B) == "$message" && $(git log -1 --format=%P) != *' '* ]] ||
    fail "No matching commit to publish."
  base=HEAD^
else
  git --literal-pathspecs add -- "${files[@]}"
fi
revision="$BRUK_INPUT_DIR/revision.json"
parent=$(jq -er .base "$revision")
tree=$(jq -er .head "$revision")
[[ $(git rev-parse "$base") == "$parent" && $(git write-tree) == "$tree" ]] ||
  fail "The checkout differs from the sealed revision."

sorted_paths() { jq -Rsc 'split("\u0000") | sort'; }
reviewed=$(printf '%s\0' "${files[@]}" | sorted_paths)
changes=$(git diff --cached --no-renames --name-only -z "$base" | sorted_paths)
[[ $changes == "$reviewed" && -z $(git ls-files --modified --others --exclude-standard) ]] ||
  fail "The checkout differs from the reviewed files."

git fetch --no-tags origin refs/heads/main
git merge-base --is-ancestor "$base" FETCH_HEAD || fail "The run includes commits outside origin/main."
if [[ $base == HEAD ]]; then
  git diff --cached --check >&2
  git diff --cached --stat >&2
  git commit -F - <<< "$message" >&2
fi
bash scripts/lint-commit-trailers.sh HEAD >&2

head=$(git rev-parse HEAD)
[[ $(git rev-parse "$head^") == "$parent" && $(git rev-parse "$head^{tree}") == "$tree" ]] ||
  fail "The commit differs from the sealed revision."
url=$(gh pr list --repo "$repo" --head "$branch" --base main --state open --json url,isCrossRepository |
  jq -r 'map(select(.isCrossRepository == false)) | .[0].url // empty')
if [[ -z $url ]]; then
  git push origin "$head:refs/heads/$branch" >&2
  url=$(gh pr create --repo "$repo" --head "$branch" --base main \
    --title "$(git log -1 --format=%s)" --body "$(git log -1 --format=%b)")
fi
gh pr view --repo "$repo" "$url" --json url,state,headRefOid,headRefName,baseRefName,isCrossRepository |
  jq -er --arg head "$head" --arg branch "$branch" '
    select(.state == "OPEN" and .headRefOid == $head and .headRefName == $branch
      and .baseRefName == "main" and .isCrossRepository == false) | .url
  ' || fail "GitHub did not confirm the requested PR at $url."
