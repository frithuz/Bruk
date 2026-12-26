#!/usr/bin/env bash
# Runs tests over and over, several copies side by side, to find the ones that pass only now and
# then (pnpm test:stress). Each copy runs `cargo nextest run --stress-count <count>` with the
# arguments given, so each test they select runs count × copies times, beside other copies of
# itself, with timing jitter on (factory-store's `testing` feature, which factory-app's tests build
# in). With no arguments it stresses factory-app's test binaries, the UI tests.
#
#   pnpm test:stress -p factory-app -E 'test(/^workspace_page_flows::/)'
#   pnpm test:stress --count 50 --copies 2 -p factory-app -E 'test(/^module_slots_flows::/)'
#   BRUK_JITTER_SEED=<seed> pnpm test:stress --count 1 --copies 1 -p factory-app --test <binary> -- <test>
#
# Options, before the arguments for nextest:
#   --count <n>    how many times each copy runs each test (10)
#   --copies <n>   how many copies run side by side (4)
#   --no-jitter    leave the timing jitter off
#
# It lists each test that failed, with how many of its runs failed and the jitter seed of each
# failed run, which BRUK_JITTER_SEED replays, and shows what one failed run of each printed. Each
# copy's whole output is in target/stress. It exits 1 when a test failed, and 2 for an argument it
# doesn't take. It keeps to the bash 3.2 macOS ships and to POSIX awk.
set -euo pipefail

usage_error() {
  echo "error: $1" >&2
  echo "usage: $0 [--count <n>] [--copies <n>] [--no-jitter] [<cargo nextest run arguments>...]" >&2
  exit 2
}

count=10
copies=4
jitter=true
while [[ $# -gt 0 ]]; do
  case "$1" in
    --count | --copies)
      if [[ $# -lt 2 ]]; then usage_error "$1 needs a value"; fi
      if [[ ! "$2" =~ ^[1-9][0-9]*$ ]]; then usage_error "$1 takes a whole number above 0, not '$2'"; fi
      if [[ "$1" == --count ]]; then count="$2"; else copies="$2"; fi
      shift 2
      ;;
    --no-jitter)
      jitter=false
      shift
      ;;
    -h | --help)
      awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *) break ;;
  esac
done
if [[ $# -eq 0 ]]; then
  set -- -p factory-app --test '*'
fi

if ! command -v cargo-nextest >/dev/null 2>&1; then
  echo "error: cargo-nextest not found. Run \`pnpm install\`, then run tests through pnpm, as in \`pnpm test:stress\`." >&2
  exit 1
fi

if [[ "$jitter" == true ]]; then
  # A seed given replays its pauses in every copy; otherwise each test process takes its own.
  export BRUK_JITTER=1
  jitter_note="with timing jitter"
  if [[ -n "${BRUK_JITTER_SEED:-}" ]]; then jitter_note="with timing jitter, seed $BRUK_JITTER_SEED"; fi
else
  unset BRUK_JITTER BRUK_JITTER_SEED
  jitter_note="without timing jitter"
fi

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
logs="${CARGO_TARGET_DIR:-$root/target}/stress"
rm -rf "$logs"
mkdir -p "$logs"

# Built once, so the copies don't each wait on Cargo's lock to build it.
cargo nextest run --no-run "$@"

echo "Running $copies copies side by side, each running each test $count times, $jitter_note."
pids=()
stop_copies() {
  if [[ ${#pids[@]} -gt 0 ]]; then kill "${pids[@]}" 2>/dev/null || true; fi
}
trap 'stop_copies; exit 130' INT
trap 'stop_copies; exit 143' TERM
copy=1
while [[ $copy -le $copies ]]; do
  # Plain text, which the summary below reads; no retries, so a test that fails once counts.
  cargo nextest run --color never --stress-count "$count" --no-fail-fast --retries 0 "$@" \
    >"$logs/copy-$copy.log" 2>&1 &
  pids+=("$!")
  copy=$((copy + 1))
done

exit_codes=()
for pid in "${pids[@]}"; do
  code=0
  wait "$pid" || code=$?
  exit_codes+=("$code")
done
pids=()
trap - INT TERM

# The failed runs, from the status lines in each copy's final summary, with the seeds and the first
# output of each test's failures from the lines the copy printed as it went.
summary="$(awk -v runs=$((count * copies)) '
  FNR == 1 { in_summary = 0; current = "" }
  /^ *Summary \[/ { in_summary = 1; current = ""; next }
  match($0, /^ *[A-Z][A-Z-]*( [0-9A-Z][A-Z-]*)* +\[ *[0-9.]+s\] (\[ *[0-9]+\/[0-9]+\] )?(\( *[0-9]+\/[0-9]+\) )?/) {
    status = substr($0, 1, RLENGTH)
    test_name = substr($0, RLENGTH + 1)
    sub(/^ +/, "", status)
    sub(/ +\[.*/, "", status)
    current = ""
    if (status == "PASS" || status == "SKIP" || status == "SLOW" || status == "LEAK" || status ~ /^TRY / || status == "FLAKY") next
    if (in_summary) {
      if (!(test_name in failed)) order[++tests] = test_name
      failed[test_name]++
    } else {
      current = test_name
      if (!(test_name in shown)) { shown[test_name] = 1; capturing[test_name] = 1 } else capturing[test_name] = 0
    }
    next
  }
  # The end of what a failed test printed.
  /^ *(Stress test |─|Cancelling|\(TRY)/ { current = ""; next }
  current != "" {
    if (match($0, /BRUK_JITTER_SEED=[0-9]+/)) seeds[current] = seeds[current] " " substr($0, RSTART + 17, RLENGTH - 17)
    if (capturing[current]) output[current] = output[current] "\n    " $0
  }
  END {
    for (i = 1; i <= tests; i++) {
      t = order[i]
      line = sprintf("  %d of %d runs failed: %s", failed[t], runs, t)
      if (seeds[t] != "") line = line " (seeds" seeds[t] ")"
      print line
    }
    for (i = 1; i <= tests; i++) {
      t = order[i]
      if (output[t] != "") printf "\nWhat a failed run of %s printed:%s\n", t, output[t]
    }
  }
' "$logs"/copy-*.log)"

broken=""
copy=1
for code in "${exit_codes[@]}"; do
  # nextest exits 100 when tests fail; anything else means the copy didn't run them all.
  if [[ "$code" -ne 0 && "$code" -ne 100 ]]; then
    broken="$broken $copy"
  fi
  copy=$((copy + 1))
done

if [[ -n "$summary" ]]; then
  echo
  echo "Failed:"
  printf '%s\n' "$summary"
fi
for copy in $broken; do
  echo
  echo "Copy $copy stopped with exit ${exit_codes[$((copy - 1))]}; the end of what it printed ($logs/copy-$copy.log):"
  tail -n 40 "$logs/copy-$copy.log" | sed 's/^/    /'
done
echo
echo "Each copy's output is in $logs."
if [[ -n "$summary" || -n "$broken" ]]; then
  exit 1
fi
echo "No test failed."
