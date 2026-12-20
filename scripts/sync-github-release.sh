#!/usr/bin/env bash
# Inspect or synchronize the rolling draft with the tools available on ubuntu-slim.
# Usage: sync-github-release.sh check-draft --repo OWNER/REPO --expected-tag vX.Y.Z \
#          --expected-version X.Y.Z [--head REF] [--repo-dir DIR] [--github-output PATH]
#        sync-github-release.sh sync --repo OWNER/REPO --tag vX.Y.Z --target SHA \
#          --mode draft|publish-rolling [--notes-file PATH] --asset PATH ...
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$script_dir/release-api.sh"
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
  api GET "repos/$1/releases?per_page=100" --paginate --jq '
    .[] | [.id, .draft, .prerelease, .tag_name, .target_commitish] | @tsv'
}

list_assets() {
  api GET "repos/$1/releases/$2/assets?per_page=100" --paginate --jq '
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

# Validate the complete payload before touching a rolling draft. Do not follow
# filenames from checksum files. Each checksum must name its own sibling.
validate_payload() {
  local required path name seen= checksum data digest
  required="$(required_assets "$1")"
  shift
  for path in "$@"; do
    name=${path##*/}
    [[ -f "$path" && ! -L "$path" && -r "$path" && -s "$path" ]] || fail "missing or empty asset: $path"
    [[ "$name" =~ ^[A-Za-z0-9_.-]+$ ]] && has_line "$required" "$name" || fail "unexpected asset: $name"
    if has_line "$seen" "$name"; then fail "duplicate asset: $name"; fi
    seen+="$name"$'\n'
  done
  while IFS= read -r name; do
    has_line "$seen" "$name" || fail "missing required asset: $name"
  done <<< "$required"
  for checksum in "$@"; do
    [[ "$checksum" == *.sha256 ]] || continue
    name=${checksum##*/}
    name=${name%.sha256}
    for data in "$@"; do
      [[ "${data##*/}" == "$name" ]] || continue
      if command -v sha256sum >/dev/null; then
        digest="$(sha256sum < "$data")"
      else
        digest="$(shasum -a 256 < "$data")"
      fi
      cmp -s "$checksum" - <<< "${digest%% *}  $name" || fail "checksum mismatch: $name"
    done
  done
}

# The updater follows releases/latest. Compare complete numeric versions and
# exclude drafts, prereleases and unrelated tags from the ordering.
make_latest() {
  local tag=$1 releases=$2 id draft pre name target highest
  if [[ ! "$tag" =~ $stable_re ]]; then
    echo false
    return
  fi
  highest="$(
    {
      echo "$tag"
      while IFS=$'\t' read -r id draft pre name target; do
        if [[ "$draft" == false && "$pre" == false && "$name" =~ $stable_re ]]; then
          echo "$name"
        fi
      done <<< "$releases"
    } | LC_ALL=C sort -V | tail -n 1
  )" || return 1
  if [[ "$highest" == "$tag" ]]; then echo true; else echo false; fi
}

remove_assets() {
  local repo=$1 release_id=$2 only=${3:-} only_state=${4:-} assets id state name
  assets="$(list_assets "$repo" "$release_id")"
  while IFS=$'\t' read -r id state name; do
    [[ -n "$id" ]] || continue
    [[ -z "$only" || "$name" == "$only" ]] || continue
    [[ -z "$only_state" || "$state" == "$only_state" ]] || continue
    [[ "$id" =~ ^[1-9][0-9]*$ ]] || fail "invalid release asset id"
    echo "Deleting stale asset $name (id=$id) from release $release_id..."
    api DELETE "repos/$repo/releases/assets/$id" >/dev/null
  done <<< "$assets"
}

upload_asset() {
  local repo=$1 release_id=$2 upload_url=$3 path=$4
  local name=${path##*/} mime size attempt response http_status retry_after
  case "$name" in
    *.json) mime=application/json ;;
    *.sha256|*.sig) mime='text/plain; charset=utf-8' ;;
    *) mime=application/octet-stream ;;
  esac
  size="$(wc -c < "$path")"
  size=${size//[[:space:]]/}
  echo "Uploading $name ($size bytes)..."
  for attempt in 1 2 3; do
    if gh_request POST "$upload_url?name=$name" --input "$path" --header "Content-Type: $mime" \
        --jq '[.name, .state, .size] | @tsv'; then
      if [[ "$response" == "$name"$'\t'uploaded$'\t'"$size" ]]; then
        return
      fi
      echo "Incomplete upload of $name" >&2
      retry_after=
    elif ! retryable && [[ "$http_status" != 422 || "$response" != *already_exists* ]]; then
      remove_assets "$repo" "$release_id" "$name" incomplete
      fail "could not upload $name"
    fi
    # A failed upload can leave a 'starter' or even a complete asset if the
    # connection dropped after the server committed. Clean just that name.
    remove_assets "$repo" "$release_id" "$name"
    retry_delay "$attempt"
  done
}

# GitHub may return canonical owner and repository capitalization. Limit
# case-insensitive matching to this check and keep the host and path fixed.
valid_upload_url() (
  shopt -s nocasematch
  [[ "$1" == "https://uploads.github.com/repos/$2/releases/$3/assets" ]]
)

read_draft() {
  local repo=$1 expected_id=$2 tag=$3 target=$4 prerelease=$5 draft pre name sha
  IFS=$'\t' read -r id draft pre name sha upload_url <<< "$6"
  [[ "$id" =~ ^[1-9][0-9]*$ && ( "$expected_id" == 0 || "$id" == "$expected_id" ) &&
     "$draft" == true && "$pre" == "$prerelease" && "$name" == "$tag" && "$sha" == "$target" ]] ||
    fail "unexpected draft response"
  upload_url=${upload_url%%\{*}
  valid_upload_url "$upload_url" "$repo" "$id" || fail "missing or unexpected upload_url"
}

sync_release() {
  local repo= tag= target= mode= notes= prerelease=false path
  local -a paths=() fields=()
  while (($#)); do
    (($# >= 2)) || fail "missing value for $1"
    case "$1" in
      --repo) repo=$2 ;;
      --tag) tag=$2 ;;
      --target) target=$2 ;;
      --mode) mode=$2 ;;
      --notes-file) notes=$2 ;;
      --asset) paths+=("$2") ;;
      *) fail "unknown option $1" ;;
    esac
    shift 2
  done
  [[ "$mode" == draft || "$mode" == publish-rolling ]] || fail "invalid --mode"
  [[ "${GH_TOKEN:-}" =~ [^[:space:]] ]] || fail "GH_TOKEN (RELEASE_TOKEN) is required to synchronize GitHub Releases"
  [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || fail "--repo must be OWNER/REPO"
  [[ "$target" =~ ^[0-9a-f]{40}$ ]] || fail "--target must be a pinned commit SHA"
  if [[ "$tag" =~ $prerelease_re ]]; then
    prerelease=true
  else
    [[ "$tag" =~ $stable_re ]] || fail "invalid --tag"
  fi
  ((${#paths[@]})) || fail "missing release assets"
  validate_payload "$tag" "${paths[@]}"
  fields=(-f "tag_name=$tag" -f "target_commitish=$target" -f "name=$tag" -F draft=true -F "prerelease=$prerelease")
  if [[ -f "$notes" ]] && grep -q '[^[:space:]]' "$notes"; then
    fields+=(-F "body=@$notes")
  else
    notes=
  fi

  local endpoint="repos/$repo/releases" releases draft_id draft_tag draft_target
  local response http_status retry_after attempt id upload_url
  local filter='[.id, .draft, .prerelease, .tag_name, .target_commitish, .upload_url] | @tsv'
  for attempt in 1 2 3; do
    releases="$(list_releases "$repo")"
    find_rolling_draft "$releases" "$tag"
    if ((draft_id)); then
      echo "Moving draft $draft_id ($draft_tag) to $tag at ${target:0:7}..."
      # Do not retarget a complete old inventory. If listing or deleting assets
      # fails, check-draft must still see the old commit or an incomplete draft.
      response="$(api GET "$endpoint/$draft_id" --jq "$filter")"
      read_draft "$repo" "$draft_id" "$draft_tag" "$draft_target" "$prerelease" "$response"
      remove_assets "$repo" "$id"
      response="$(api PATCH "$endpoint/$draft_id" "${fields[@]}" --jq "$filter")"
      break
    fi
    # Re-list on a failed POST before creating another draft. The first might
    # already exist even if the client never received its response.
    echo "Creating draft $tag at ${target:0:7}..."
    local -a create=("${fields[@]}")
    if [[ -z "$notes" ]]; then create+=(-F generate_release_notes=true); fi
    if gh_request POST "$endpoint" "${create[@]}" --jq "$filter"; then break; fi
    retryable || fail "could not create draft"
    retry_delay "$attempt"
  done

  read_draft "$repo" "$draft_id" "$tag" "$target" "$prerelease" "$response"
  for path in "${paths[@]}"; do
    upload_asset "$repo" "$id" "$upload_url" "$path"
  done

  local assets missing stale latest
  assets="$(list_assets "$repo" "$id")"
  check_assets "$tag" "$assets"
  [[ -z "$missing" && -z "$stale" ]] || fail "incomplete release $tag (missing: $missing, stale: $stale)"
  if [[ "$mode" == publish-rolling ]]; then
    releases="$(list_releases "$repo")"
    find_rolling_draft "$releases" "$tag"
    [[ "$draft_id" == "$id" && "$draft_tag" == "$tag" && "$draft_target" == "$target" ]] ||
      fail "rolling draft changed during upload"
    latest="$(make_latest "$tag" "$releases")"
    response="$(api PATCH "$endpoint/$id" -F draft=false -f "make_latest=$latest" --jq '[.id, .draft] | @tsv')"
    [[ "$response" == "$id"$'\t'false ]] || fail "unexpected publish response"
    echo "Published release $tag."
  else
    echo "Draft release $tag ready for human approval."
  fi
}

case "${1:-}" in
  check-draft) shift; check_draft "$@" ;;
  sync) shift; sync_release "$@" ;;
  *) fail "expected check-draft or sync" ;;
esac
