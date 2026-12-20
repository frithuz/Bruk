# One fresh checkout per test, including when Bats inherits a hook environment.
setup_test_repo() {
  bats_require_minimum_version 1.5.0
  local key
  for key in "${!GIT_@}"; do unset "$key"; done
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
  export GIT_AUTHOR_NAME=Test GIT_AUTHOR_EMAIL=test@example.com
  export GIT_COMMITTER_NAME=Test GIT_COMMITTER_EMAIL=test@example.com

  scripts="$BATS_TEST_DIRNAME/.."
  mkdir "$BATS_TEST_TMPDIR/test repo"
  cd "$BATS_TEST_TMPDIR/test repo"
  git init -q -b main
  test_commit init
  initial="$(git rev-parse HEAD)"
}

test_commit() {
  git commit -q --allow-empty -m "$1"
}
