#!/usr/bin/env bats

setup() {
  root="$BATS_TEST_DIRNAME/../.."
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
  cd "$BATS_TEST_TMPDIR"
  git init -q
  mkdir -p scripts crates/one/src crates/two/src
  cp -R "$root/etc" .
  cp "$root/scripts/lint-fix.sh" scripts/
  jq '{private, packageManager, scripts}' "$root/package.json" > package.json
  export PATH="$PWD:$PATH"
  cat > cargo <<'SH'
#!/bin/sh
echo "$CARGO_BUILD_JOBS $*" >> calls
if [ "$1" = clippy ]; then
  if [ "$2" != --fix ]; then exit "${CHECK_EXIT:-0}"; fi
  if [ -n "$FIX" ]; then echo fixed > crates/one/src/lib.rs; fi
  exit "${CLIPPY_EXIT:-0}"
fi
SH
  chmod +x cargo
}

@test "postinstall includes only one copy of the hooks and keeps other includes" {
  git config --local --add include.path ../other
  sh etc/git/install.sh
  sh etc/git/install.sh
  [ "$(git config --local --get-all include.path)" = $'../other\n../etc/git/config' ]
  [ "$(git config --get hook.clippy-fix.event)" = pre-commit ]
  [ "$(git config --get hook.zizmor.event)" = pre-commit ]
}

@test "pre-commit audits the checkout and propagates zizmor failures" {
  sh etc/git/install.sh
  cat > zizmor <<'SH'
#!/bin/sh
echo "$*" > audit
exit "${ZIZMOR_EXIT:-0}"
SH
  chmod +x zizmor
  git hook run pre-commit
  [ "$(cat audit)" = '--strict-collection --persona=auditor -- .' ]
  export ZIZMOR_EXIT=1
  run git hook run pre-commit
  [ "$status" -ne 0 ]
}

@test "the hook skips non-Rust commits" {
  git add package.json
  pnpm lint:fix --staged
  [ ! -e calls ]
}

@test "the system Bash handles multiple crates and newlines in source paths" {
  touch $'crates/one/src/line\nbreak.rs' crates/two/Cargo.toml
  git add crates
  export CHECK_EXIT=101
  run /bin/bash scripts/lint-fix.sh --staged
  [ "$status" -eq 101 ]
  grep -qx '3 fmt -p one -p two' calls
  grep -qx '3 clippy --all-targets --locked -p one -p two -- -D warnings' calls
  grep -qx '3 clippy --fix --locked --allow-dirty --all-targets -p one -p two' calls
}

@test "a commit that passes runs Clippy once, without a fix pass" {
  touch crates/one/src/lib.rs
  git add crates/one
  pnpm lint:fix --staged
  [ "$(cat calls)" = $'3 fmt -p one\n3 clippy --all-targets --locked -p one -- -D warnings' ]
}

@test "manual lint:fix runs on the whole workspace" {
  pnpm lint:fix
  grep -qx '3 clippy --fix --locked --allow-dirty --all-targets --workspace' calls
  grep -qx '3 fmt --all' calls
}

@test "fixes and formats each staged crate once and leaves edits for review" {
  echo original > crates/one/src/lib.rs
  touch "crates/one/src/with spaces.rs"
  git add crates/one
  touch crates/two/src/unrelated.rs
  export FIX=1 CHECK_EXIT=101
  run pnpm lint:fix --staged
  [ "$status" -ne 0 ]
  [[ "$output" == *"Review the diff"* ]]
  [ "$(git show :crates/one/src/lib.rs)" = original ]
  [ "$(cat crates/one/src/lib.rs)" = fixed ]
  [ "$(grep -cx '3 clippy --fix --locked --allow-dirty --all-targets -p one' calls)" -eq 1 ]
  [ "$(tail -1 calls)" = '3 fmt -p one' ]

  git add crates/one
  export CHECK_EXIT=0
  pnpm lint:fix --staged
  [ "$(tail -1 calls)" = '3 clippy --all-targets --locked -p one -- -D warnings' ]
}

@test "the hook protects partially staged files before running either tool" {
  echo staged > crates/one/src/lib.rs
  git add crates/one
  echo unstaged >> crates/one/src/lib.rs
  run pnpm lint:fix --staged
  [ "$status" -ne 0 ]
  [[ "$output" == *"unstaged Rust changes"* ]]
  [[ "$output" == *"crates/one/src/lib.rs"* ]]
  [ ! -e calls ]
}

@test "a failed fix pass blocks the commit" {
  touch crates/one/Cargo.toml
  git add crates/one
  export CHECK_EXIT=101 CLIPPY_EXIT=1
  run pnpm lint:fix --staged
  [ "$status" -ne 0 ]
  [ "$(tail -1 calls)" = '3 clippy --fix --locked --allow-dirty --all-targets -p one' ]
}

@test "pre-commit rejects warnings left after a successful Clippy fix pass" {
  sh etc/git/install.sh
  printf '#!/bin/sh\nexit 0\n' > zizmor
  chmod +x zizmor
  touch crates/one/src/lib.rs
  git add crates/one
  export CHECK_EXIT=101
  run git hook run pre-commit
  [ "$status" -ne 0 ]
  grep -qx '3 clippy --fix --locked --allow-dirty --all-targets -p one' calls
  [ -z "$(git ls-files --modified)" ]
}
