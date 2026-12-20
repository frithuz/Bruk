#!/usr/bin/env bash
# Print complete Collector requests in delivery order using only Bash builtins.
set -euo pipefail

usage() {
    printf 'Usage: bash example.sh [--logs-only]\n'
}

signals=(logs traces metrics)
if (( $# )); then
    (( $# == 1 )) || { usage >&2; exit 2; }
    case $1 in
        --logs-only) signals=(logs) ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
fi

dir=${BASH_SOURCE[0]%/*}
if [[ $dir == "${BASH_SOURCE[0]}" ]]; then dir=.; fi
for signal in "${signals[@]}"; do
    file="$dir/fixtures/$signal.jsonl"
    if [[ ! -f $file || ! -r $file || ! -s $file ]]; then
        printf 'Missing or empty %s fixture\n' "$signal" >&2
        exit 1
    fi
done
for signal in "${signals[@]}"; do
    printf '%s\n' "$(<"$dir/fixtures/$signal.jsonl")"
done
