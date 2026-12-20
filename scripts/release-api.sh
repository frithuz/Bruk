# Helpers for sync-github-release.sh. gh supplies authentication, JSON encoding,
# pagination and jq filters. Keep headers for status and Retry-After on errors.
gh_request() {
  local method=$1 endpoint=$2
  shift 2
  if response="$(gh api "$endpoint" --method "$method" --include "$@" 2>&1)"; then
    # A paginated response has one header block and one filtered body per page.
    response="$(awk '
      /^HTTP\/[0-9.]+ [0-9]+/ { header = 1; next }
      header && /^\r?$/ { header = 0; next }
      !header && NF { print }
    ' <<< "$response")" || return 1
    return 0
  fi
  http_status="$(awk '/^HTTP\/[0-9.]+ [0-9]+/ { code = $2 } END { print code }' <<< "$response")"
  retry_after="$(awk '
    /^HTTP\/[0-9.]+ [0-9]+/ { seconds = "" }
    tolower($1) == "retry-after:" && $2 ~ /^[0-9]+\r?$/ { seconds = int($2) }
    END { if (seconds != "") print (seconds < 1 ? 1 : (seconds > 60 ? 60 : seconds)) }
  ' <<< "$response")"
  echo "${response##*$'\n'}" >&2
  return 1
}

retryable() {
  # No status line means gh failed before receiving an HTTP response.
  case "$http_status" in
    ''|429|500|502|503|504) return 0 ;;
    *) return 1 ;;
  esac
}

retry_delay() {
  local attempt=$1
  ((attempt < 3)) || fail "GitHub request failed after $attempt attempts"
  local delay=${retry_after:-$((2 ** attempt))}
  echo "Retrying GitHub request in ${delay}s ($attempt/3)..." >&2
  sleep "$delay" || return 1
}

# GET, PATCH and DELETE may be repeated directly. A POST needs to reconcile
# any draft or starter asset left behind before retrying.
api() {
  local attempt response http_status retry_after
  for attempt in 1 2 3; do
    if gh_request "$@"; then
      printf '%s\n' "$response"
      return 0
    fi
    if [[ "$1" == DELETE && "$http_status" == 404 ]]; then
      return 0
    fi
    retryable || return 1
    retry_delay "$attempt" || return 1
  done
}
