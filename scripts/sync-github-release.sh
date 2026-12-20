#!/usr/bin/env bash
# Inspect the rolling draft with the tools available on ubuntu-slim.
# Usage: sync-github-release.sh check-draft --repo OWNER/REPO --expected-tag vX.Y.Z \
#          --expected-version X.Y.Z [--head REF] [--repo-dir DIR] [--github-output PATH]
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
version_re='[0-9]+\.[0-9]+\.[0-9]+'
stable_re="^v${version_re}$"
prerelease_re="^v${version_re}-[0-9A-Za-z.-]+$"

fail() {
  echo "error: $*" >&2
  exit 1
}

# Both the upload and the draft check need the same filenames. Only the updater
# archive omits the v prefix. latest.json is signed instead of checksummed.
required_assets() {
  local tag=$1 file platform
  for file in "Bruk-$tag-macos-arm64.dmg" "Bruk-$tag-macos-arm64.cdx.json" \
              "Bruk-${tag#v}-macos-aarch64.tar.gz"; do
    printf '%s\n' "$file" "$file.sha256"
  done
  for platform in macos-arm64 linux-x86_64 linux-arm64; do
    file="bruk-verify-$tag-$platform"
    printf '%s\n' "$file" "$file.sha256"
  done
  printf '%s\n' latest.json latest.json.sig
}

versioned_asset() {
  local version="${version_re}(-[0-9A-Za-z.-]+)?"
  local dmg="Bruk-v$version-macos-arm64\.(dmg|cdx\.json)"
  local archive="Bruk-$version-macos-aarch64\.tar\.gz"
  local verifier="bruk-verify-v$version-(macos-arm64|linux-x86_64|linux-arm64)"
  local pattern="^($dmg|$archive|$verifier)(\.sha256)?$"
  [[ "$1" =~ $pattern ]]
}

# Capture each complete paginated response before acting on it. A failure on a
# later page must fail the operation, not turn into an apparently empty result.
list_releases() {
  gh api "repos/$1/releases?per_page=100" --paginate --jq '
    .[] | [.id, .draft, .prerelease, .tag_name, .target_commitish] | @tsv'
}

list_assets() {
  gh api "repos/$1/releases/$2/assets?per_page=100" --paginate --jq '
    .[] | (if .state == "uploaded" and (.size | type) == "number" and .size > 0
           then "uploaded" else "incomplete" end) as $state |
    [.id, $state, .name] | @tsv'
}

# A rolling draft can change tags. Match the class by both the flag and tag,
# and select the greatest id across all pages, independent of API sort order.
find_rolling_draft() {
  local releases=$1 tag=$2 pattern=$stable_re prerelease=false
  local id draft pre name target count=0
  draft_id=0
  draft_tag=
  draft_target=
  if [[ "$tag" =~ $prerelease_re ]]; then
    pattern=$prerelease_re
    prerelease=true
  fi
  while IFS=$'\t' read -r id draft pre name target; do
    [[ "$draft" == true && "$pre" == "$prerelease" && "$name" =~ $pattern ]] || continue
    [[ "$id" =~ ^[1-9][0-9]*$ ]] || fail "invalid release id"
    count=$((count + 1))
    if ((id > draft_id)); then
      draft_id=$id
      draft_tag=$name
      draft_target=$target
    fi
  done <<< "$releases"
  if ((count > 1)); then
    echo "::warning::Found $count matching draft releases; using newest draft id=$draft_id." >&2
  fi
}

# Match a complete filename in a newline-delimited list. API fields are escaped
# by @tsv, so a tab or newline in a name cannot introduce another entry.
has_line() {
  [[ $'\n'"$1"$'\n' == *$'\n'"$2"$'\n'* ]]
}

check_assets() {
  local tag=$1 assets=$2 required uploaded= id state name
  missing=
  stale=
  required="$(required_assets "$tag")"
  while IFS=$'\t' read -r id state name; do
    [[ -n "$name" ]] || continue
    if [[ "$state" == uploaded ]]; then
      uploaded+="$name"$'\n'
    fi
    if versioned_asset "$name" && ! has_line "$required" "$name"; then
      stale="${stale:+$stale, }$name"
    fi
  done <<< "$assets"
  while IFS= read -r name; do
    if ! has_line "$uploaded" "$name"; then
      missing="${missing:+$missing, }$name"
    fi
  done <<< "$required"
}

evaluate_draft() {
  local repo=$1 tag=$2 head=$3 repo_dir=$4 releases assets prev_tag bumps
  local draft_id draft_tag draft_target missing stale
  needs_update=true
  if [[ ! "${GH_TOKEN:-}" =~ [^[:space:]] ]]; then
    echo "GH_TOKEN is not set; proceeding to build draft $tag."
    return
  fi
  releases="$(list_releases "$repo")"
  find_rolling_draft "$releases" "$tag"
  if ((draft_id == 0)); then
    echo "No draft release exists yet; creating draft $tag."
    return
  fi
  if [[ "$draft_tag" != "$tag" ]]; then
    echo "Draft release (id=$draft_id) will move from $draft_tag to $tag."
    return
  fi

  assets="$(list_assets "$repo" "$draft_id")"
  check_assets "$tag" "$assets"
  local label="Draft release $tag (id=$draft_id)" short="${draft_target:0:7}"
  if [[ -n "$missing" ]]; then
    echo "$label is missing required asset(s) ($missing); rebuilding."
  elif [[ -n "$stale" ]]; then
    echo "$label contains stale versioned asset(s) ($stale); rebuilding."
  elif [[ ! "$draft_target" =~ ^[0-9a-f]{40}$ ]]; then
    echo "$label target_commitish '$draft_target' is not a pinned commit SHA; rebuilding."
  elif ! git -C "$repo_dir" cat-file -e "$draft_target^{commit}" 2>/dev/null ||
       ! git -C "$repo_dir" merge-base --is-ancestor "$draft_target" "$head"; then
    echo "$label target $short is not an ancestor of $head; rebuilding."
  else
    prev_tag="$(cd "$repo_dir" && bash "$script_dir/compute-previous-tag.sh" "$head")"
    if [[ -n "$prev_tag" ]] && ! git -C "$repo_dir" merge-base --is-ancestor "$prev_tag" "$draft_target"; then
      echo "$label target $short predates latest tag $prev_tag; rebuilding."
      return
    fi
    bumps="$(git -C "$repo_dir" -c trailer.separators=':#' log \
      --format='%(trailers:key=Version-Bump,valueonly,unfold)' "$draft_target..$head")"
    if [[ -n "${bumps//[[:space:]]/}" ]]; then
      echo "New Version-Bump commit(s) landed since draft target $short; updating draft $tag."
    else
      echo "$label target $short already includes all unreleased Version-Bump commits and required assets; skipping."
      needs_update=false
    fi
  fi
}

check_draft() {
  local repo= tag= version= head=HEAD repo_dir=. github_output= needs_update
  while (($#)); do
    (($# >= 2)) || fail "missing value for $1"
    case "$1" in
      --repo) repo=$2 ;;
      --expected-tag) tag=$2 ;;
      --expected-version) version=$2 ;;
      --head) head=$2 ;;
      --repo-dir) repo_dir=$2 ;;
      --github-output) github_output=$2 ;;
      *) fail "unknown option $1" ;;
    esac
    shift 2
  done
  [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || fail "--repo must be OWNER/REPO"
  [[ "$tag" =~ $stable_re || "$tag" =~ $prerelease_re ]] || fail "invalid --expected-tag"
  [[ "$tag" == "v$version" ]] || fail "--expected-version must match --expected-tag"
  evaluate_draft "$repo" "$tag" "$head" "$repo_dir"
  if [[ -n "$github_output" ]]; then
    printf 'needs_update=%s\n' "$needs_update" >> "$github_output"
  fi
}

case "${1:-}" in
  check-draft) shift; check_draft "$@" ;;
  *) fail "expected check-draft" ;;
esac
