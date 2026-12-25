#!/usr/bin/env bash
# pnpm lint:fix runs on the workspace. The pre-commit hook selects staged crates.
set -euo pipefail

export CARGO_BUILD_JOBS=2
clippy=(cargo clippy --fix --locked --allow-dirty --all-targets)
if [[ $# -eq 0 ]]; then
  "${clippy[@]}" --workspace
  cargo fmt --all
  exit 0
fi
if [[ $# -ne 1 || $1 != --staged ]]; then
  echo "usage: pnpm lint:fix [--staged]" >&2
  exit 2
fi

# Only crate names pass through sort. Source paths can contain spaces and newlines.
# Crate directories match package names (scripts/tests/workspace.bats).
staged=$(
  git diff --cached --name-only --no-renames --diff-filter=AM -z -- 'crates/*/*.rs' 'crates/*/Cargo.toml' |
    while IFS=/ read -r -d '' _ crate _; do printf '%s\n' "$crate"; done |
    LC_ALL=C sort -u
)
[[ -n "$staged" ]] || exit 0

packages=()
sources=()
while IFS= read -r crate; do
  packages+=(-p "$crate")
  sources+=("crates/$crate/*.rs" "crates/$crate/Cargo.toml")
done <<< "$staged"

# Both tools can edit a whole crate. Protect partial staging while letting unrelated
# changes elsewhere in the workspace through Cargo's dirty check.
check_sources() {
  local changes
  changes=$(git ls-files --modified --others --exclude-standard -- "${sources[@]}")
  if [[ -n "$changes" ]]; then
    printf '%s\n%s\n' "$1" "$changes" >&2
    exit 1
  fi
}

check_sources "Stage or set aside these unstaged Rust changes before applying fixes."
cargo fmt "${packages[@]}"

# Check first, as `pnpm lint` and CI do, and fix only what fails. Cargo tracks Clippy's
# arguments and --fix adds its own, so a fix pass rechecks every workspace crate the staged
# ones depend on, and the next check does it again. A commit that passes skips both.
status=0
cargo clippy --all-targets --locked "${packages[@]}" -- -D warnings || status=$?
if [[ $status -ne 0 ]] && "${clippy[@]}" "${packages[@]}"; then
  cargo fmt "${packages[@]}"
fi
check_sources "Clippy or rustfmt changed files. Review the diff, stage the fixes and retry the commit."
exit "$status"
