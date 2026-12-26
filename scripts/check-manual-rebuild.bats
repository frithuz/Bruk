#!/usr/bin/env bats
# pnpm pipeline manual. Keep the entire sequence in one test so both readers
# see incremental builds in one disposable workspace, even under parallel Bats.
setup() {
  if [[ "$(uname -s)" != Darwin ]]; then skip "the manual rebuild check runs on macOS"; fi
  root="$(cd "$BATS_TEST_DIRNAME/.." && pwd -P)"
  local work="$BATS_TEST_TMPDIR/checkout"
  mkdir "$work"
  cd "$root"
  cp Cargo.toml Cargo.lock rust-toolchain.toml deny.toml nsh.json build-channel channels.json "$work"
  cp -R .cargo assets crates man protocol scripts "$work"
  # The desktop embeds files from examples. Leave the standalone module's
  # build outputs and vendored dependencies in the original checkout.
  set -o pipefail
  tar --exclude=target --exclude=.pnpm --exclude=node_modules -cf - examples | tar -C "$work" -xf -
  ln -s "$root/.pnpm" "$work/.pnpm"
  ln -s "$root/node_modules" "$work/node_modules"
  cd "$work"
  unset CARGO_BUILD_BUILD_DIR
  export CARGO_TARGET_DIR="$PWD/target" CARGO_BUILD_JOBS=2 CARGO_NET_OFFLINE=true
  export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=none CARGO_TERM_COLOR=never
}

stage() {
  printf '# [%ss] Checking %s\n' "$SECONDS" "$1" >&3
  echo "Checking $1"
}

# libtest returns success when even a misspelled selection runs zero cases.
# Check that all requested tests actually passed.
check_rust() {
  local crate=$1
  shift
  local suite=(--lib)
  if [[ "$crate" == factory-app ]]; then suite=(--test flows); fi
  run cargo test --frozen -p "$crate" "${suite[@]}" -- --exact --test-threads=1 "$@"
  if [[ "$status" != 0 || "$output" != *"test result: ok. $# passed;"* ]]; then
    echo "$output" >&2
    return 1
  fi
}

check() {
  stage "$1"
  shift
  local help=(manual::resources manual::installed_manual)
  local flows=(installed_manual_opens_each_public_page_and_every_repeated_heading)
  local selection
  for selection in "$@"; do
    case "$selection" in
      *::*) help+=("$selection") ;;
      *) flows+=("$selection") ;;
    esac
  done
  check_rust factory-manual tests::catalog
  cargo build --frozen -p factory-mcp --example help
  bash scripts/check-mcp.sh "$CARGO_TARGET_DIR/debug/examples/help" 0.0.0 "${help[@]}"
  check_rust factory-app "${flows[@]/#/documentation_flows::}"
}

insert_heading() {
  awk -v title="$1" -v body="$2" '
    /^## Approval and waiting cycles$/ { n++; print "## " title "\n\n" body "\n" }
    { print }
    END { if (n != 1) exit 1 }
  ' "$root/$charts" > "$charts"
}

check_collision() {
  stage "duplicate heading diagnostic"
  insert_heading 'Approval and waiting cycles!' Introduction.
  local first second expected
  first="$(awk '/^## Approval and waiting cycles!$/ { print NR }' "$charts")"
  second="$(awk '/^## Approval and waiting cycles$/ { print NR }' "$charts")"
  expected="workflows/statecharts.md: duplicate heading ID #approval-and-waiting-cycles for \"Approval and waiting cycles!\" (line $first) and \"Approval and waiting cycles\" (line $second). Give the new heading a distinct ID with {#distinct-id} and keep the published ID on the original."
  run cargo build --frozen -p factory-manual
  if [[ "$status" == 0 || "$output" != *"$expected"* ]]; then
    echo "Expected: $expected" >&2
    echo "$output" >&2
    return 1
  fi
  cp "$root/$charts" "$charts"
}

@test "the catalog, help executable and desktop follow manual changes across rebuilds" {
  local examples=(workflows::list_examples workflows::get_example manual::search)
  local navigation=(contents_are_one_tab_stop_and_arrows_select_and_disclose_nested_pages
                    contents_reach_every_page_once_and_indexes_open_separately
                    outline_jumps_and_the_sidebar_fits_at_minimum_size)
  local search=search_keeps_the_shared_order_and_query_across_visits
  local charts=man/workflows/statecharts.md index=man/README.md projects=man/projects/README.md
  local about=man/about/README.md topic=man/about/fixture.md renamed=man/about/renamed.md

  check "original manual" "${examples[@]}" "${navigation[@]}" "$search"

  awk '{print} /^id: greeting$/ {n++; print "description: Try retry-check next."}
       END {if (n != 1) exit 1}' "$root/$charts" > "$charts"
  check "earlier example match" "${examples[@]}" manual::fixture_earlier_example
  cp "$root/$charts" "$charts"

  awk '
    NR == FNR { if (index($0, "](agents/README.md)")) { agents=$0; a++ }; next }
    index($0, "](agents/README.md)") { next }
    index($0, "](projects/README.md)") { print agents; p++ }
    { print }
    END { if (a != 1 || p != 1) exit 1 }
  ' "$root/$index" "$root/$index" > "$index"
  insert_heading "Outline fixture" "An extra section."
  check "reordered topics and inserted heading" manual::fixture_editorial_order manual::read_docs "${navigation[@]}"
  cp "$root/$index" "$index"
  cp "$root/$charts" "$charts"

  printf '\n## Retry Step on a failed run\n\nHow do I retry a failed check?\n' >> "$projects"
  check "same heading on two pages" manual::fixture_earlier_page "$search"
  cp "$root/$projects" "$projects"
  check_collision

  printf '\n## Offline fixture\n\nChanged in place.\n' >> "$about"
  check "edit in place"

  [[ ! -e "$topic" && ! -e "$renamed" ]]
  printf '# Fixture\n\n## Repeat\n\nFirst.\n\n## Repeat {#other-repeat}\n\nSecond.\n' > "$topic"
  cp "$root/$about" "$about"
  printf '\n[Fixture](fixture.md)\n' >> "$about"
  check "added page with repeated headings" manual::fixture_repeated_headings

  mv "$topic" "$renamed"
  cp "$root/$about" "$about"
  printf '\n[Fixture](renamed.md)\n' >> "$about"
  check "renamed page"

  rm "$renamed"
  cp "$root/$about" "$about"
  diff -r "$root/man" man
  check "removed page and restored manual" manual::read_docs "${navigation[@]}" "$search"
}
