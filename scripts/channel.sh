#!/usr/bin/env bash
# Validate both identity definitions and the selected Native Shell settings before compilation.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
jq=node_modules/.bin/jq
if [[ ! -x "$jq" ]]; then
  echo 'error: run pnpm install to install jq' >&2
  exit 1
fi

validate() {
  local channel="$1"
  case "$channel" in
    dev|release) ;;
    *) echo "error: invalid build channel '$channel'" >&2; exit 1 ;;
  esac
  "$jq" -en --arg channel "$channel" --rawfile selected build-channel \
    --slurpfile specs channels.json --slurpfile config nsh.json '
    def nonempty: type == "string" and test("\\S");
    def identity: (.name | nonempty) and (.id | nonempty) and (.icon | nonempty);
    if ($selected | trim) != $channel
    then error("unexpected build channel (expected \($channel))") else . end |
    $specs[0] as $s |
    if ($specs | length) != 1 or
       ($s.dev | identity and .updates == false | not) or
       ($s.release | identity and .updates == true | not) or
       $s.dev.name == $s.release.name or $s.dev.id == $s.release.id or $s.dev.icon == $s.release.icon
    then error("invalid or conflicting identities in channels.json") else . end |
    $s[$channel] as $expected |
    $config[0] |
    if ($config | length) != 1 or
       .name != $expected.name or .id != $expected.id or .icon != $expected.icon or
       (.version | test("^[0-9]+[.][0-9]+[.][0-9]+(-[0-9A-Za-z.-]+)?([+][0-9A-Za-z.-]+)?$") | not) or
       has("dataDir") or has("logDir") or
       .window.restoreBounds != ($channel == "release")
    then error("unexpected or missing nsh.json settings for \($channel)") else . end |
    if $expected.updates then
      .version != "0.0.0" and .updater.github == "frithuz/Bruk" and (.updater.publicKey | nonempty)
    else has("updater") | not end |
    if . then true else error("invalid updater policy or version for \($channel)") end
  ' >/dev/null || exit 1
}

case "${1-}" in
  validate) validate "${2-}" ;;
  stamp-release)
    # Only the release job stamps the throwaway checkout where stamp-version.sh ran.
    if [[ "${GITHUB_ACTIONS:-}" != true || ! "${GITHUB_WORKSPACE:-}" -ef . ]]; then
      echo 'error: stamp-release requires the disposable release workspace' >&2
      exit 1
    fi
    validate dev
    temp="$(mktemp -d .channel-XXXXXXXX)"
    trap 'rm -rf "$temp"' EXIT
    "$jq" -e --slurpfile specs channels.json --arg version "${RELEASE_VERSION:-}" '
      ((env.UPDATER_PUBLIC_KEY // "") | gsub("\\s"; "")) as $key |
      if .version != $version or .version == "0.0.0" or $key == ""
      then error("missing updater public key or incorrect release version") else . end |
      . + ($specs[0].release | {name, id, icon}) |
      .window.restoreBounds = true |
      .updater = {github: "frithuz/Bruk", publicKey: $key}
    ' nsh.json > "$temp/nsh.json"
    echo release > "$temp/build-channel"
    mv "$temp/nsh.json" nsh.json
    mv "$temp/build-channel" build-channel
    validate release
    ;;
  *) echo "usage: $0 validate dev|release | stamp-release" >&2; exit 2 ;;
esac
