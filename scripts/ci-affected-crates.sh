#!/usr/bin/env bash
# Works out which workspace crates CI lints and tests, and on which platforms, and which of the UI
# test binaries it stresses (scripts/stress.sh), from a git diff:
#
#   scripts/ci-affected-crates.sh --base <ref> --head <ref> [--github-output <file>]
#   scripts/ci-affected-crates.sh --full [--github-output <file>]
#   scripts/ci-affected-crates.sh --full --print domain_test_args   # one output, alone
#
# Without --base it plans the whole workspace, as --full does. It prints the plan, and with
# --github-output appends its outputs to that GitHub Actions file. It reads Cargo.toml and the
# members' manifests itself, so it needs no Rust toolchain and runs in the lightweight ubuntu-slim
# planning jobs, and it keeps to the bash 3.2 macOS ships and to POSIX awk. Sourced, it only
# defines its lists and functions, which scripts/tests/ci-affected-crates.bats tests.

# Cross-platform domain crates, checked and tested on Linux runners.
DOMAIN_CRATES="
factory-types
factory-flags
factory-logging
factory-module-api
factory-module-protocol
factory-module-sdk
factory-acp
factory-module-claude
factory-module-codex
factory-module-antigravity
factory-module-github
factory-module-langfuse
factory-module-openrouter
factory-module-itsaplan
factory-modules
factory-machines
factory-github
factory-secrets
factory-config
factory-mcp
factory-manual
factory-workflows
factory-workflow-runtime
factory-chat
factory-runner-api
factory-runner
factory-storage
factory-licenses
factory-core
"

# Domain crates that also contain #[cfg(target_os = "macos")] code paths and tests, or depend on
# how the macOS kernel behaves (factory-types' child-process helper, and the module host's process
# service built on it), so they're also checked and tested on macOS when affected.
MACOS_SENSITIVE_DOMAIN_CRATES="
factory-types
factory-logging
factory-config
factory-modules
factory-secrets
factory-chat
"

# Crates that can't run cargo test (the macOS binary-only crate, which has no tests).
TEST_EXCLUDED_CRATES="factory-desktop"

# The crate whose integration test binaries are the UI tests, which CI also stresses: on a pull
# request, those the change touches, or all of them when it touches what they're all built from.
UI_TEST_CRATE="factory-app"

# Files whose change invalidates crate-level scoping and runs CI on the whole workspace. pnpm
# installs the toolchain, the crates and the tools CI runs, so its files count.
GLOBAL_TRIGGER_FILES="
Cargo.toml
Cargo.lock
.cargo/config.toml
.config/nextest.toml
rust-toolchain.toml
package.json
pnpm-workspace.yaml
pnpm-lock.yaml
nsh.json
build-channel
channels.json
clippy.toml
scripts/ci-affected-crates.sh
.github/workflows/lint.yml
.github/workflows/test.yml
"

GLOBAL_TRIGGER_PREFIXES=".github/actions/setup-rust/"

# Paths outside the crates that feed specific crates, as <prefix>:<crate>,<crate>: a folder, or a
# file (deny.toml's allowed licenses have to match factory-licenses' own, which its tests check).
EXTRA_PATH_TO_CRATES="protocol/:factory-module-protocol,factory-module-sdk
examples/native-module/:factory-module-sdk,factory-app
scripts/test-native-sdk.py:factory-module-sdk
scripts/module-conformance:factory-module-sdk
scripts/test-module-conformance.py:factory-module-sdk
scripts/telemetry/langfuse/managed.json:factory-module-langfuse
man/:factory-manual scripts/check-mcp.py:factory-mcp
scripts/xstate-graph.mjs:factory-mcp
assets/:factory-app,factory-desktop deny.toml:factory-licenses
scripts/channel.py:factory-app scripts/self-host.py:factory-app
scripts/check-channel-startup.py:factory-app
scripts/package-app.sh:factory-app scripts/run-signed-dev.sh:factory-app
scripts/sign-dev.sh:factory-app scripts/apply-macos-icon.sh:factory-app
scripts/db-path.sh:factory-config"

# The outputs, in the order the plan prints them.
OUTPUT_NAMES="full_workspace run_domain_clippy run_domain_test run_macos_clippy run_macos_test
run_ui_stress domain_clippy_args domain_test_args macos_clippy_args macos_test_args ui_stress_args"

# Prints what CI needs from the Cargo.toml in $2. With $1 root, a "member <path>" line for each
# workspace member. With $1 crate, "name <name>", "libtest false" when [lib] turns its tests off,
# and a "dep <key>" line for each dependency: normal, dev, build or target-specific, inline or a
# table of its own. It drops comments and follows values that span lines to their end.
manifest_facts() {
  awk -v mode="$1" '
    # Sets code to the line without its comment, and nest to how many more brackets and braces
    # it opens than it closes, outside strings.
    function scan(line,   i, c, quote) {
      code = ""; nest = 0; quote = ""
      for (i = 1; i <= length(line); i++) {
        c = substr(line, i, 1)
        if (quote != "") { if (c == quote) quote = "" }
        else if (c == "#") break
        else if (c == "\"" || c == "\047") quote = c
        else if (c == "[" || c == "{") nest++
        else if (c == "]" || c == "}") nest--
        code = code c
      }
    }
    function print_strings(s, prefix) {
      while (match(s, /"[^"]*"/)) {
        print prefix substr(s, RSTART + 1, RLENGTH - 2)
        s = substr(s, RSTART + RLENGTH)
      }
    }
    {
      scan($0)
      if (depth > 0) {
        if (members) print_strings(code, "member ")
        depth += nest
        if (depth <= 0) { depth = 0; members = 0 }
        next
      }
      if (code ~ /^[ \t]*\[/) {
        header = code
        sub(/^[ \t]*\[/, "", header)
        sub(/\][ \t]*$/, "", header)
        sub(/^[ \t]+/, "", header)
        sub(/[ \t]+$/, "", header)
        dotted = "." header
        if (header ~ /^\[/) section = "other"
        else if (header == "workspace" || header == "package" || header == "lib") section = header
        else if (dotted ~ /\.(dev-|build-)?dependencies$/) section = "deps"
        else if (dotted ~ /\.(dev-|build-)?dependencies\.[A-Za-z0-9_-]+$/) {
          section = "other"
          if (mode == "crate") { sub(/.*\./, "", header); print "dep " header }
        }
        else section = "other"
        next
      }
      if (match(code, /^[ \t]*[A-Za-z0-9_-]+[ \t]*(\.[ \t]*[A-Za-z0-9_-]+[ \t]*)*=/)) {
        key = code
        sub(/^[ \t]+/, "", key)
        sub(/[ \t.=].*/, "", key)
        value = substr(code, RSTART + RLENGTH)
        if (mode == "root" && section == "workspace" && key == "members") {
          print_strings(value, "member ")
          if (nest > 0) members = 1
        } else if (mode == "crate" && section == "package" && key == "name") {
          if (match(value, /"[^"]*"/)) print "name " substr(value, RSTART + 1, RLENGTH - 2)
        } else if (mode == "crate" && section == "lib" && key == "test") {
          if (value ~ /^[ \t]*false/) print "libtest false"
        } else if (mode == "crate" && section == "deps") {
          print "dep " key
        }
      }
      depth = nest > 0 ? nest : 0
    }
  ' "$2"
}

# Prints the workspace whose root is $1: a "crate <name> <dir> <testable>" line for each member,
# where testable is true when it has library or integration tests CI runs, and a
# "dep <crate> <key>" line for each dependency each one names.
load_workspace() {
  local root="$1" members member manifest facts name testable test_file
  members="$(manifest_facts root "$root/Cargo.toml" | sed -n 's/^member //p')"
  while IFS= read -r member; do
    [[ -n "$member" ]] || continue
    member="${member%/}"
    manifest="$root/$member/Cargo.toml"
    if [[ ! -f "$manifest" ]]; then
      echo "error: workspace member $member has no Cargo.toml" >&2
      return 1
    fi
    facts="$(manifest_facts crate "$manifest")"
    name="$(awk '!found && sub(/^name /, "") { print; found = 1 }' <<<"$facts")"
    case "$name" in
      "" | *[!a-z0-9-]*)
        echo "error: invalid crate name '$name' in $member" >&2
        return 1
        ;;
    esac
    testable=false
    if ! in_list "$name" "$TEST_EXCLUDED_CRATES"; then
      if [[ -f "$root/$member/src/lib.rs" ]] && ! grep -qx 'libtest false' <<<"$facts"; then
        testable=true
      fi
      for test_file in "$root/$member"/tests/*.rs; do
        if [[ -f "$test_file" ]]; then testable=true; fi
        break
      done
    fi
    echo "crate $name $member $testable"
    awk -v crate="$name" 'sub(/^dep /, "") { print "dep " crate " " $0 }' <<<"$facts"
  done <<<"$members"
}

# Whether the whitespace-separated words of $2 include $1.
in_list() {
  local word
  for word in $2; do
    if [[ "$word" == "$1" ]]; then return 0; fi
  done
  return 1
}

# Whether $1 starts with one of the whitespace-separated prefixes in $2.
has_prefix() {
  local prefix
  for prefix in $2; do
    case "$1" in "$prefix"*) return 0 ;; esac
  done
  return 1
}

# The words of $1, one a line, sorted and without repeats; and sets of them.
words() { printf '%s\n' $1 | awk 'NF' | sort -u; }
intersect() { comm -12 <(words "$1") <(words "$2"); }
minus() { comm -23 <(words "$1") <(words "$2"); }
union() { words "$1 $2"; }
count() { set -- $1; echo $#; }
nonempty() { if [[ -n "${1//[[:space:]]/}" ]]; then echo true; else echo false; fi; }

pkg_flags() {
  local flags="" crate
  for crate in $1; do flags="$flags -p $crate"; done
  echo "${flags# }"
}

# Cargo's arguments for the integration test binaries in $2 of the crate $1, or none for none.
test_flags() {
  local flags="" name
  for name in $2; do flags="$flags --test $name"; done
  if [[ -n "$flags" ]]; then echo "-p $1$flags"; fi
}

# The integration test binaries of the crate in the folder $1, as Cargo names them: one for each
# tests/<name>.rs and each tests/<name>/main.rs.
test_binaries() {
  local file name
  for file in "$1"/tests/*.rs "$1"/tests/*/main.rs; do
    [[ -f "$file" ]] || continue
    name="${file#"$1"/tests/}"
    name="${name%.rs}"
    name="${name%/main}"
    echo "$name"
  done | sort -u
}

# Whether $2, a path in the crate folder $1, belongs to one integration test binary alone:
# tests/<name>.rs, or a file in tests/<name>/ beside its main.rs. Prints that binary's name unless
# the change removed it. A file the binaries share, such as tests/common/mod.rs, belongs to none.
own_test_binary() {
  local rest="${2#tests/}" name
  if [[ "$rest" == "$2" ]]; then return 1; fi
  case "$rest" in
    */*)
      name="${rest%%/*}"
      if [[ -f "$1/tests/$name/main.rs" ]]; then
        echo "$name"
        return 0
      fi
      ;;
    *.rs)
      if [[ -f "$1/$2" ]]; then echo "${rest%.rs}"; fi
      return 0
      ;;
  esac
  return 1
}

# The crates in $1 and every crate that depends on one of them, directly or not, in the workspace
# load_workspace printed as $2.
expand_reverse_deps() {
  local affected="$1" edges crate dep changed=true
  # Only dependencies on workspace crates can lead to more of them.
  edges="$(awk '
    $1 == "crate" { workspace[$2] = 1 }
    $1 == "dep" { n++; from[n] = $2; to[n] = $3 }
    END { for (i = 1; i <= n; i++) if (to[i] in workspace) print from[i], to[i] }
  ' <<<"$2")"
  while [[ "$changed" == true ]]; do
    changed=false
    while read -r crate dep; do
      if [[ -n "$dep" ]] && in_list "$dep" "$affected" && ! in_list "$crate" "$affected"; then
        affected="$affected $crate"
        changed=true
      fi
    done <<<"$edges"
  done
  words "$affected"
}

usage_error() {
  echo "error: $1" >&2
  echo "usage: $0 [--base <ref> [--head <ref>] | --full] [--github-output <file>] [--print <output>]" >&2
  exit 2
}

main() {
  local base="" head="HEAD" full=false github_output="" print=""
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --base | --head | --github-output | --print)
        if [[ $# -lt 2 ]]; then usage_error "$1 needs a value"; fi
        case "$1" in
          --base) base="$2" ;;
          --head) head="$2" ;;
          --github-output) github_output="$2" ;;
          --print) print="$2" ;;
        esac
        shift 2
        ;;
      --full)
        full=true
        shift
        ;;
      -h | --help)
        awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
        return 0
        ;;
      *) usage_error "unknown argument: $1" ;;
    esac
  done
  if [[ -n "$print" ]] && ! in_list "$print" "$OUTPUT_NAMES"; then
    usage_error "--print takes one of: $(echo $OUTPUT_NAMES)"
  fi

  local root workspace all_crates testable_crates crate_lines
  root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  workspace="$(load_workspace "$root")"
  crate_lines="$(awk '$1 == "crate"' <<<"$workspace")"
  all_crates="$(awk '{ print $2 }' <<<"$crate_lines")"
  testable_crates="$(awk '$4 == "true" { print $2 }' <<<"$crate_lines")"

  # directly: the crates a changed path is in or feeds; besides_ui_tests: the same, less the UI test
  # crate where the path belongs to one of its test binaries alone, which ui_tests lists.
  local reason="explicit --full or missing base ref" directly="" changed path matched
  local besides_ui_tests="" ui_tests="" ui_test _ name dir entry mapped crate
  if [[ -z "$base" ]]; then full=true; fi
  if [[ "$full" != true ]]; then
    if changed="$(git -C "$root" diff --name-only "$base...$head" 2>/dev/null)" ||
      changed="$(git -C "$root" diff --name-only "$base..$head" 2>/dev/null)"; then
      while IFS= read -r path; do
        [[ -n "$path" ]] || continue
        if in_list "$path" "$GLOBAL_TRIGGER_FILES" || has_prefix "$path" "$GLOBAL_TRIGGER_PREFIXES"; then
          full=true
          reason="global trigger changed: $path"
          break
        fi
        matched=false
        while read -r _ name dir _; do
          case "$path" in
            "$dir"/*)
              directly="$directly $name"
              if [[ "$name" == "$UI_TEST_CRATE" ]] &&
                ui_test="$(own_test_binary "$root/$dir" "${path#"$dir"/}")"; then
                ui_tests="$ui_tests $ui_test"
              else
                besides_ui_tests="$besides_ui_tests $name"
              fi
              matched=true
              break
              ;;
          esac
        done <<<"$crate_lines"
        if [[ "$matched" == true ]]; then continue; fi
        for entry in $EXTRA_PATH_TO_CRATES; do
          case "$path" in
            "${entry%%:*}"*)
              mapped="${entry#*:}"
              for crate in ${mapped//,/ }; do
                if in_list "$crate" "$all_crates"; then
                  directly="$directly $crate"
                  besides_ui_tests="$besides_ui_tests $crate"
                fi
              done
              break
              ;;
          esac
        done
      done <<<"$changed"
      if [[ "$full" != true ]]; then
        directly="$(words "$directly")"
        if [[ -n "$directly" ]]; then
          reason="scoped to $(count "$directly") changed crate(s)"
        else
          reason="no Rust crates affected"
        fi
      fi
    else
      full=true
      reason="git diff failed for $base..$head"
    fi
  fi

  local affected domain_pkgs domain_test_pkgs macos_pkgs macos_clippy_args macos_test_args
  local run_macos_clippy run_macos_test
  if [[ "$full" == true ]]; then
    affected="$(words "$all_crates")"
    # On full runs (pushes to main, say), macOS lints and tests the whole workspace, to warm
    # sccache and check every crate's macOS-only #[cfg] paths.
    macos_clippy_args="--workspace"
    macos_test_args="--workspace"
    for crate in $TEST_EXCLUDED_CRATES; do macos_test_args="$macos_test_args --exclude $crate"; done
    run_macos_clippy=true
    run_macos_test=true
  else
    affected="$(expand_reverse_deps "$directly" "$workspace")"
    # macOS takes the affected UI crates, and the affected domain crates with macOS-only paths.
    macos_pkgs="$(union "$(minus "$affected" "$DOMAIN_CRATES")" "$(intersect "$affected" "$MACOS_SENSITIVE_DOMAIN_CRATES")")"
    macos_clippy_args="$(pkg_flags "$macos_pkgs")"
    macos_test_args="$(pkg_flags "$(intersect "$macos_pkgs" "$testable_crates")")"
    run_macos_clippy="$(nonempty "$macos_clippy_args")"
    run_macos_test="$(nonempty "$macos_test_args")"
  fi
  domain_pkgs="$(intersect "$affected" "$DOMAIN_CRATES")"
  domain_test_pkgs="$(intersect "$domain_pkgs" "$testable_crates")"

  # The UI test binaries to stress: every one on a full run, or when the change reaches the UI test
  # crate other than through files of its test binaries alone; otherwise the binaries it touched.
  local ui_dir ui_stress_tests=""
  ui_dir="$(awk -v crate="$UI_TEST_CRATE" '$2 == crate { print $3 }' <<<"$crate_lines")"
  if [[ -n "$ui_dir" ]]; then
    if [[ "$full" == true ]] ||
      in_list "$UI_TEST_CRATE" "$(expand_reverse_deps "$(words "$besides_ui_tests")" "$workspace")"; then
      ui_stress_tests="$(test_binaries "$root/$ui_dir")"
    else
      ui_stress_tests="$(words "$ui_tests")"
    fi
  fi

  local outputs
  outputs="full_workspace=$full
run_domain_clippy=$(nonempty "$domain_pkgs")
run_domain_test=$(nonempty "$domain_test_pkgs")
run_macos_clippy=$run_macos_clippy
run_macos_test=$run_macos_test
run_ui_stress=$(nonempty "$ui_stress_tests")
domain_clippy_args=$(pkg_flags "$domain_pkgs")
domain_test_args=$(pkg_flags "$domain_test_pkgs")
macos_clippy_args=$macos_clippy_args
macos_test_args=$macos_test_args
ui_stress_args=$(test_flags "$UI_TEST_CRATE" "$ui_stress_tests")"

  if [[ -n "$print" ]]; then
    sed -n "s/^$print=//p" <<<"$outputs"
    return 0
  fi

  local listed=""
  for crate in $affected; do listed="${listed:+$listed, }$crate"; done
  echo "CI plan ($reason):"
  echo "  affected crates ($(count "$affected")): ${listed:-(none)}"
  sed 's/^/  /' <<<"$outputs"
  if [[ -n "$github_output" ]]; then
    printf '%s\n' "$outputs" >>"$github_output"
  fi
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  set -euo pipefail
  export LC_ALL=C
  main "$@"
fi
