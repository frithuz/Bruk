#!/bin/sh
set -eu

fail() {
    printf 'Git configuration setup failed. %s\n' "$1" >&2
    exit 1
}

cd "$(dirname "$0")/../.." || fail "Cannot enter the project root."

if [ ! -e .git ]; then
    echo "Skipping Git configuration setup outside a Git checkout."
    exit 0
fi

command -v git >/dev/null || fail "Install Git and rerun pnpm run postinstall."
common_dir=$(git rev-parse --git-common-dir) || fail "Cannot locate the Git configuration."
if [ "$common_dir" != .git ]; then
    echo "Skipping shared or external Git configuration at $common_dir. Run pnpm run postinstall in the main checkout."
    exit 0
fi

# Check the proposed configuration before making it part of every Git command.
[ -r etc/git/config ] || fail "Cannot read etc/git/config."
git config list --file etc/git/config --includes >/dev/null ||
    fail "Git could not parse etc/git/config or one of its includes."

# Git resolves include.path relative to .git/config. Preserve unrelated includes.
config=../etc/git/config
includes=$(git config get --local --all --fixed-value --value="$config" include.path) || {
    # Git returns 1 for a missing value. Other failures must stop the install.
    [ "$?" -eq 1 ] || fail "Cannot read include.path from .git/config."
}

# Add the include if missing or collapse duplicates into a single entry.
if [ "$includes" != "$config" ]; then
    git config set --local --all --fixed-value --value="$config" include.path "$config" ||
        fail "Cannot update include.path in .git/config."
fi

git config get --local --includes --fixed-value --value="$config" include.path >/dev/null ||
    fail "Cannot verify that .git/config includes etc/git/config."
echo "Git now includes the project configuration from etc/git/config."
