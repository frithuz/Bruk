#!/usr/bin/env bash
# Both verification steps run in the prepared worktree. Keep the checks
# sequential and report all findings in the same repair request.
set -euo pipefail
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE

check() {
  local code=0
  printf '\n$ %s\n' "$*"
  "$@" 2>&1 || code=$?
  printf '%s exited %d\n' "$*" "$code"
  # Missing executables, permission errors and signals stop the workflow.
  if (( code >= 126 )); then exit "$code"; fi
  return "$code"
}

# The publisher checks the staged diff. Include new files here without
# changing the worktree's index or staging file contents.
check_whitespace() (
  dir=$(mktemp -d) || exit 1
  export GIT_INDEX_FILE="$dir/index"
  trap 'if [[ -f $GIT_INDEX_FILE ]]; then rm "$GIT_INDEX_FILE"; fi; rmdir "$dir"' EXIT
  git read-tree HEAD && git add --intent-to-add -- . && git diff --check HEAD
)

# Report lint findings as a failed build (101). Preserve nextest's status
# on failure so an incomplete test run still stops even when lint failed.
status=0
# Run CI's lint-checks tasks directly. The pipeline would repeat installation
# and check generated lockfiles outside the prepared workspace.
for task in repo:fmt:check lint:modules lint:protocol repo:lint:nsh repo:lint:licenses lint zizmor; do
  check pnpm "$task" || status=101
done
check check_whitespace || status=101
check pnpm test --frozen --no-fail-fast || status=$?
exit "$status"
