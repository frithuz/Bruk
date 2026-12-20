#!/usr/bin/env bash
# Standalone receiver-side example. The CLI reads captures as data, never as SQL.
set -euo pipefail

usage() {
    printf 'Usage: bash run.sh [--view NAME] [--] FILE.jsonl [FILE.jsonl ...]\n'
    printf 'Views: %s operations plan_samples\n' "${reports[*]}"
}

reports=(reviewers red_tests plans costs rework criteria divergence durations waits trends)
view=
files=()
while (( $# )); do
    case $1 in
        --view|--view=*)
            if [[ $1 == --view ]]; then
                (( $# >= 2 )) || { usage >&2; exit 2; }
                shift
            fi
            view=${1#--view=}
            allowed=false
            for name in "${reports[@]}" operations plan_samples; do
                if [[ $view == "$name" ]]; then allowed=true; break; fi
            done
            if [[ $allowed == false ]]; then usage >&2; exit 2; fi
            ;;
        -h|--help) usage; exit 0 ;;
        --) shift; files+=("$@"); break ;;
        -*) usage >&2; exit 2 ;;
        *) files+=("$1") ;;
    esac
    shift
done
(( ${#files[@]} )) || { usage >&2; exit 2; }
if [[ -n $view ]]; then reports=("$view"); fi

dir=${BASH_SOURCE[0]%/*}
if [[ $dir == "${BASH_SOURCE[0]}" ]]; then dir=.; fi
for file in "$dir/load.sql" "$dir/queries.sql" "${files[@]}"; do
    if [[ ! -f $file || ! -r $file ]]; then
        printf 'Expected a readable regular file\n' >&2
        exit 1
    fi
done

sql() {
    local quote="'" lf="'||char(10)||'" cr="'||char(13)||'" path
    printf '%s\n' 'PRAGMA temp_store=MEMORY;' \
        'CREATE TABLE files(body TEXT NOT NULL CHECK(instr(body, char(0)) = 0));'
    for file in "${files[@]}"; do
        # Double SQL quotes first. Keep even a multiline path on one CLI line.
        path=${file//$quote/$quote$quote}
        path=${path//$'\n'/$lf}
        path=${path//$'\r'/$cr}
        printf "INSERT INTO files VALUES(CAST(readfile('%s') AS TEXT));\n" "$path"
    done
    printf '%s\n' "$(<"$dir/load.sql")" "$(<"$dir/queries.sql")"
    printf '%s\n' ".print '{\"duplicates\":'" 'SELECT counts FROM duplicates;'
    for report in "${reports[@]}"; do
        # The CLI's JSON mode prints nothing for an empty result.
        printf '%s\n' ".print ',\"$report\":'" \
            "CREATE TEMP TABLE report AS SELECT * FROM $report;" \
            "SELECT '[]' WHERE NOT EXISTS (SELECT 1 FROM report);" \
            '.mode json' 'SELECT * FROM report;' '.mode list' 'DROP TABLE report;'
    done
    printf '%s\n' ".print '}'"
}

# Ignore personal SQLite startup commands and don't print a partial report on error.
output=$(sql | sqlite3 -batch -bail -init /dev/null :memory:)
printf '%s\n' "$output"
