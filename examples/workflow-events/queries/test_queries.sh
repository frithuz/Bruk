#!/usr/bin/env bash
# Offline regression suite. Each case supplies Collector JSON Lines to the
# same in-memory input table, loader and views used by run.sh.
set -euo pipefail

dir=${BASH_SOURCE[0]%/*}
if [[ $dir != "${BASH_SOURCE[0]}" ]]; then CDPATH= cd -- "$dir"; fi

database() {
    sqlite3 -batch -bail -init /dev/null :memory: <<SQL
PRAGMA temp_store=MEMORY;
CREATE TABLE files(body TEXT NOT NULL CHECK(instr(body, char(0)) = 0));
$1
.read load.sql
.read queries.sql
$2
SQL
}

# File names and statements here are part of the tests. Captures enter
# SQLite only through readfile(), including for the negative cases.
inputs() {
    local file
    for file in "$@"; do
        printf "INSERT INTO files VALUES(CAST(readfile('fixtures/%s.jsonl') AS TEXT));\n" "$file"
    done
}

fail() {
    printf 'FAIL %s\n' "$*" >&2
    exit 1
}

check() {
    local name=$1 setup=$2 statements failures
    IFS= read -r -d '' statements || :
    failures=$(database "$setup" "
CREATE TEMP TABLE checks(description, passed);
$statements
SELECT description FROM checks WHERE passed IS NOT 1
UNION ALL SELECT 'no assertions' WHERE NOT EXISTS (SELECT 1 FROM checks);
") || fail "$name (SQL error)"
    [[ -z $failures ]] || fail "$name ($failures)"
    printf 'ok %s\n' "$name"
}

sample=$(inputs logs traces metrics)
logs=$(inputs logs)
check decisions "$sample" <<'SQL'
INSERT INTO checks SELECT 'reviewer totals', count(*) = 2 AND
    count(*) FILTER (WHERE reviewer='correctness' AND reviews=2 AND reviews_with_gaps=0
      AND findings=1 AND valid=1 AND invalid=0 AND unknown_verdict=0 AND fixed=1
      AND dismissed=0 AND unresolved=0 AND missing_disposition=0) = 1 AND
    count(*) FILTER (WHERE reviewer='style' AND reviews=2 AND reviews_with_gaps=0
      AND findings=3 AND valid=0 AND invalid=1 AND unknown_verdict=2 AND fixed=0
      AND dismissed=1 AND unresolved=1 AND missing_disposition=1) = 1 FROM reviewers;
INSERT INTO checks SELECT 'red tests', count(*)=1 AND eligible=5 AND edited=1
    AND unchanged=2 AND missing_comparisons=2 AND classified=3 FROM red_tests;
INSERT INTO checks SELECT 'rework', count(*)=1 AND reopens=1 AND reopens_without_criteria=0
    AND missing_references=0 AND retries=1 AND starts=2 FROM rework;
INSERT INTO checks SELECT 'criteria', count(*)=2 AND count(DISTINCT criterion)=2
    AND count(*) FILTER (WHERE criterion IN ('correctness','coverage')
      AND reason='omission' AND reopens=1)=2 FROM criteria;
INSERT INTO checks SELECT 'divergence', count(*)=1 AND assessed=2 AND deviates=1 AND matches=1
    AND unassessed=1 AND unmatched_approval=1 AND units_without_comparison=1 FROM divergence;
INSERT INTO checks SELECT 'duplicates', count(*)=1 AND json_extract(counts,'$.logs')=2
    AND json_extract(counts,'$.spans')=1 FROM duplicates;
SQL

check claims_and_baseline_identity "$(inputs cases/claims)" <<'SQL'
INSERT INTO checks SELECT 'claim is not independent validation', count(*)=1
    AND findings=1 AND valid=0 AND unknown_verdict=1 FROM reviewers;
INSERT INTO checks SELECT 'retry is not a reopen', count(*)=0 FROM criteria;
INSERT INTO checks SELECT 'different baseline', count(*)=1 AND classified=0 FROM red_tests;
SQL

check missing_evidence_and_out_of_order_disposition "$(inputs cases/missing)" <<'SQL'
INSERT INTO checks SELECT 'latest disposition', count(*)=1 AND reviews_with_gaps=1
    AND findings=1 AND valid=1 AND fixed=1 FROM reviewers;
INSERT INTO checks SELECT 'criterion gap', count(*)=1 AND reopens=1
    AND reopens_without_criteria=1 AND missing_references=1 AND retries=0 AND starts=0 FROM rework;
SQL

check planning_models "$sample" <<'SQL'
INSERT INTO checks SELECT 'samples, revisions and retries', count(*)=3 AND
    count(*) FILTER (WHERE samples=1 AND planning_model='gpt-5.5' AND mean_revisions=1 AND retries=1)=1 AND
    count(*) FILTER (WHERE samples=1 AND planning_model='mixed' AND mean_revisions=1 AND retries=0)=1 AND
    count(*) FILTER (WHERE samples=1 AND planning_model='unknown' AND mean_revisions=0 AND retries=0)=1
    FROM plans;
SQL

check plans_before_approval "$(inputs cases/approval)" <<'SQL'
INSERT INTO checks SELECT 'revision after approval', count(*)=1 AND planning_model='gpt-5.5'
    AND plans=2 AND samples=0 AND revisions IS NULL AND mean_revisions IS NULL AND retries=0
    AND missing_history=1 AND not_approved=1 FROM plans;
SQL

check repeated_zero_revision "$(inputs cases/revisions)" <<'SQL'
INSERT INTO checks SELECT 'missing revision one', count(*)=1 AND missing_history=1
    AND mean_revisions IS NULL FROM plans;
SQL

check late_accounting "$sample" <<'SQL'
INSERT INTO checks SELECT 'estimate', count(*)=1 AND estimated_micros=400
    FROM costs WHERE reported_micros=200;
INSERT INTO checks SELECT 'partial after late charge', count(*)=1 AND observations=3
    AND unreported=1 AND coverage='partial' AND work_unit='ce41507b4c0e4597cd13bad42174566e'
    FROM costs WHERE reported_micros=800;
INSERT INTO checks SELECT 'run without accounting', count(*)=3
    AND count(*) FILTER (WHERE coverage='no_accounting')=3
    FROM costs WHERE run_id='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
INSERT INTO checks SELECT 'shared', count(*)=1 AND reported_micros=50 FROM costs WHERE bucket='shared';
INSERT INTO checks SELECT 'unlinked', count(*)=1 AND reported_micros=2200 FROM costs WHERE bucket='unlinked';
INSERT INTO checks SELECT 'observations', sum(observations)=8 FROM costs;
INSERT INTO checks SELECT 'delta total', count(*)=1 AND total=7 FROM trends;
SQL

# The first trace request lacks the late 500 micro-USD observation.
check before_late_charge "$(inputs logs traces)
UPDATE files SET body=substr(body,1,instr(body,char(10))) WHERE rowid=2;" <<'SQL'
INSERT INTO checks SELECT 'same work unit', count(*)=1 AND reported_micros=300
    FROM costs WHERE work_unit='ce41507b4c0e4597cd13bad42174566e';
SQL

check zero_price_and_separate_observations "$(inputs cases/zero cases/zero-spans)" <<'SQL'
INSERT INTO checks SELECT 'zero, after-turn estimate and ignored sources', count(*)=1
    AND observations=3 AND reported_micros=0 AND estimated_micros=15 FROM costs;
SQL

check duration_cohorts_and_restart "$sample" <<'SQL'
WITH baseline AS (SELECT * FROM durations WHERE step_id='tests.baseline'),
expected(cpu_model, physical_cores, launch_gib_floor, finish_gib_floor, timed, mean_ms) AS (
    VALUES ('Apple M4',10,8,4,1,100), ('Apple M4',10,8,4,2,115),
           ('Apple M2',8,0,0,1,170), ('Apple M2',8,0,0,2,200)
)
INSERT INTO checks SELECT 'baseline groups', count(*)=4 AND sum(timed)=6
    AND count(*) FILTER (WHERE unmatched_run IS NULL AND timing='span')=4
    AND NOT EXISTS (SELECT * FROM expected EXCEPT
        SELECT cpu_model, physical_cores, launch_gib_floor, finish_gib_floor, timed, mean_ms FROM baseline)
    FROM baseline;
INSERT INTO checks SELECT 'child wait', count(*)=1 AND mean_ms=40 FROM waits;
INSERT INTO checks SELECT 'untimed operation', count(*)=1 AND missing_metadata=1
    AND timed=0 AND mean_ms IS NULL FROM durations WHERE timing='unknown';
SQL

check partial_machine_and_opaque_ids "$(inputs cases/opaque cases/opaque-spans)" <<'SQL'
INSERT INTO checks SELECT 'span takes precedence', count(*)=1 AND unmatched_run='dddddddddddddddddddddddddddddddd'
    AND cpu_model IS NULL AND physical_cores IS NULL AND missing_metadata=0 AND partial=1
    AND timing='span' AND mean_ms=250 FROM durations;
SQL
check opaque_log_fallback "$(inputs cases/opaque)" <<'SQL'
INSERT INTO checks SELECT 'log duration', count(*)=1 AND timing='log' AND mean_ms=240 FROM durations;
SQL

check unidentified_operations "$(inputs cases/unidentified cases/unidentified-spans)" <<'SQL'
INSERT INTO checks SELECT 'attempts stay separate', count(*)=2 AND count(DISTINCT unidentified_attempt)=2
    AND count(*) FILTER (WHERE unmatched_run='dddddddddddddddddddddddddddddddd')=2
    AND count(*) FILTER (WHERE mean_ms=50 AND active_samples=0 AND mean_active_ms IS NULL)=1
    AND count(*) FILTER (WHERE mean_ms=750 AND active_samples=1 AND mean_active_ms=100)=1
    FROM durations;
SQL

# Compare every default report, including ordering. The sample has one or
# two lines per file. Put line two before line one and reverse the files.
reversed="$sample
CREATE TABLE backwards AS
SELECT substr(body,instr(body,char(10))+1) || substr(body,1,instr(body,char(10))) AS body
FROM files ORDER BY rowid DESC;
DELETE FROM files;
INSERT INTO files SELECT body FROM backwards ORDER BY rowid;"
answers='.mode json
SELECT * FROM reviewers;
SELECT * FROM red_tests;
SELECT * FROM plans;
SELECT * FROM rework;
SELECT * FROM criteria;
SELECT * FROM divergence;'
reports="$answers
SELECT * FROM duplicates;
SELECT * FROM costs;
SELECT * FROM durations;
SELECT * FROM waits;
SELECT * FROM trends;"
forward=$(database "$sample" "$reports") || fail reverse_delivery
backward=$(database "$reversed" "$reports") || fail reverse_delivery
[[ $forward == "$backward" ]] || fail reverse_delivery
printf 'ok reverse_delivery\n'

# Replay real records under other services, scopes and schema versions.
# A leaked record would increase the duplicate counts even if it never
# appeared in a report.
log_scope='$.resourceLogs[0].scopeLogs[0]'
log_records="$log_scope.logRecords"
unsupported="$logs
CREATE TABLE original AS SELECT substr(body,1,instr(body,char(10))) AS request FROM files;
INSERT INTO files SELECT json_set(request,'$.resourceLogs[0].resource.attributes[0].value.stringValue','other') FROM original;
INSERT INTO files SELECT json_set(request,'$log_scope.scope.name','other') FROM original;
INSERT INTO files SELECT json_set(request,'$log_scope.scope.version','2') FROM original;
INSERT INTO files SELECT json_set(request,'$log_records',
  json_array(json_set(json_extract(request,'$log_records[0]'),'$.attributes[2].value.intValue','2'))) FROM original;
INSERT INTO files VALUES('{\"resourceLogs\":[{}]}');"
check logs_only_and_unsupported_input "$unsupported" <<'SQL'
INSERT INTO checks SELECT 'log replays', count(*)=1 AND json_extract(counts,'$.logs')=2
    AND json_extract(counts,'$.spans')=0 FROM duplicates;
INSERT INTO checks SELECT 'no accounting', count(*)=6 AND count(*) FILTER (
    WHERE coverage='no_traces' AND observations=0 AND reported_micros IS NULL
      AND estimated_micros IS NULL)=6 FROM costs;
INSERT INTO checks SELECT 'timing sources', count(DISTINCT timing)=2
    AND count(*) FILTER (WHERE timing IN ('log','unknown'))=count(*) FROM durations;
INSERT INTO checks SELECT 'no waits', count(*)=0 FROM waits;
INSERT INTO checks SELECT 'no trends', count(*)=0 FROM trends;
SQL
full_answers=$(database "$sample" "$answers") || fail logs_only_answers
log_answers=$(database "$unsupported" "$answers") || fail logs_only_answers
[[ $full_answers == "$log_answers" ]] || fail logs_only_answers
clean=$(database "$logs" "$reports") || fail unrelated_records
filtered=$(database "$unsupported" "$reports") || fail unrelated_records
[[ $clean == "$filtered" ]] || fail unrelated_records

spans='$.resourceSpans[0].scopeSpans[0].spans'
points='$.resourceMetrics[0].scopeMetrics[0].metrics[0].sum.dataPoints'
# Keep all comparison arithmetic above 2^53 on integer paths. Later
# copies disagree with the first delivery. Delta points always add.
precise="$(inputs cases/zero cases/zero-spans metrics)
UPDATE files SET body=json_set(body,
  '$spans[0].startTimeUnixNano','1770000000000000001',
  '$spans[0].endTimeUnixNano','1770000000000000002',
  '$spans[1].attributes[7].value.intValue','9007199254740993') WHERE rowid=2;
INSERT INTO files SELECT json_set(body,'$log_records[0].attributes[6].value.stringValue','other') FROM files WHERE rowid=1;
INSERT INTO files SELECT json_set(body,'$spans[1].attributes[7].value.intValue',42) FROM files WHERE rowid=2;
INSERT INTO files SELECT body FROM files WHERE rowid=3;"
check exact_integers_and_first_delivery "$precise" <<'SQL'
INSERT INTO checks SELECT 'nanoseconds', count(*)=1 AND elapsed_ns=1
    AND step_id='implementation.solve' FROM operations;
INSERT INTO checks SELECT 'micro-USD', count(*)=1 AND reported_micros=9007199254740993
    AND typeof(reported_micros)='integer' FROM costs;
INSERT INTO checks SELECT 'delta windows', count(*)=1 AND total=14 FROM trends;
SQL

reject() {
    local name=$1 diagnostic
    if diagnostic=$(database "$2" '' 2>&1); then
        fail "$name (invalid input accepted)"
    fi
    case $diagnostic in
        *'constraint failed'*|*'malformed JSON'*) ;;
        *) fail "$name ($diagnostic)" ;;
    esac
}

mutate() {
    local fixture=$1 path=$2 value=$3
    reject "$fixture $path = $value" "$(inputs "$fixture")
UPDATE files SET body=json_set(body,'$path',json('$value'));"
}

# Check each array independently, including elements which SQLite might
# otherwise treat as nested JSON or coerce to a number.
collection() {
    local fixture=$1 path=$2 value
    mutate "$fixture" "$path" '{}'
    for value in null '"{}"' 1 false '[]'; do
        mutate "$fixture" "$path[0]" "$value"
    done
}

for signal in Logs Spans Metrics; do
    case $signal in
        Logs) fixture=cases/zero; items=logRecords ;;
        Spans) fixture=cases/zero-spans; items=spans ;;
        Metrics) fixture=metrics; items=metrics ;;
    esac
    resource="$.resource$signal"
    scopes="$resource[0].scope$signal"
    collection "$fixture" "$resource"
    collection "$fixture" "$resource[0].resource.attributes"
    collection "$fixture" "$scopes"
    collection "$fixture" "$scopes[0].scope.attributes"
    collection "$fixture" "$scopes[0].$items"
    collection "$fixture" "$scopes[0].$items[0].attributes"
done
collection metrics "$points"
collection metrics "$points[0].attributes"
printf 'ok malformed_collections\n'

reject malformed_json "INSERT INTO files VALUES('{');"
reject unsupported_envelope "INSERT INTO files VALUES('{}');"
mutate cases/zero "$log_records[0].timeUnixNano" true
mutate cases/zero-spans "$spans[0].startTimeUnixNano" true
mutate cases/zero-spans "$spans[0].endTimeUnixNano" true
for value in true '"wrong"' '"9223372036854775808"'; do
    mutate cases/zero-spans "$spans[1].attributes[7].value.intValue" "$value"
done
mutate metrics "${points%.dataPoints}.aggregationTemporality" true
mutate metrics "$points[0].asDouble" true
mutate metrics "$points[0].asDouble" 1e500
reject overflow_total "$(inputs metrics)
UPDATE files SET body=json_set(body,'$points[0].asDouble',1e308);
INSERT INTO files SELECT body FROM files;"
printf 'ok unsupported_input_and_overflow\n'
