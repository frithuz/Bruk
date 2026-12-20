#!/usr/bin/env bats

@test "workflow event examples reproduce Collector requests with Bash alone" {
  local source="$BATS_TEST_DIRNAME/../../examples/workflow-events/queries"
  cd "$BATS_TEST_TMPDIR"
  mkdir "query example" empty
  cp -R "$source/example.sh" "$source/fixtures" "query example/"

  PATH="$PWD/empty" /bin/bash "query example/example.sh" > full
  PATH="$PWD/empty" /bin/bash "query example/example.sh" > again
  cmp full again
  cat "$source"/fixtures/{logs,traces,metrics}.jsonl > expected
  cmp expected full
  jq -es '
    def logs: .resourceLogs[0].scopeLogs[0].logRecords;
    def spans: .resourceSpans[0].scopeSpans[0].spans;
    (map(keys) == [["resourceLogs"], ["resourceLogs"], ["resourceSpans"], ["resourceSpans"], ["resourceMetrics"]])
    and ((.[0] | logs | length) == 50)
    and ((.[1] | logs | length) == 2)
    and ((.[1] | logs) - (.[0] | logs) == [])
    and ((.[2] | spans | length) == 41)
    and (.[3] | spans | length == 2 and .[0] == .[1])
    and ((.[3] | spans[0].endTimeUnixNano) < (.[2] | spans | map(.endTimeUnixNano) | max))
  ' full

  # A Logs-only export works even when the other signals are absent.
  rm "query example/fixtures/"{traces,metrics}.jsonl
  PATH="$PWD/empty" /bin/bash "query example/example.sh" --logs-only > logs
  cmp "$source/fixtures/logs.jsonl" logs
  run /bin/bash "query example/example.sh"
  [ "$status" -ne 0 ]
  [[ $output == *"traces fixture"* ]]
}

@test "standalone SQLite workflow regressions identify the failing case" {
  local source="$BATS_TEST_DIRNAME/../../examples/workflow-events/queries"
  cd "$BATS_TEST_TMPDIR"
  mkdir "standalone queries" tools
  cp -R "$source"/{test_queries.sh,load.sql,queries.sql,fixtures} "standalone queries/"
  ln -s "$(command -v sqlite3)" tools/sqlite3

  local script="standalone queries/test_queries.sh"
  run env PATH="$PWD/tools" /bin/bash "$script"
  [ "$status" -eq 0 ]
  [[ $output == *"ok unsupported_input_and_overflow"* ]]

  # Change only the disposable copy. The original decisions expect five eligible slices.
  local original
  original=$(<"$script")
  printf '%s\n' "${original/eligible=5/eligible=6}" > "$script"
  run env PATH="$PWD/tools" /bin/bash "$script"
  [ "$status" -ne 0 ]
  [[ $output == *"FAIL decisions (red tests)"* ]]
}

@test "workflow query CLI treats paths as data and rejects partial reports" {
  local source="$BATS_TEST_DIRNAME/../../examples/workflow-events/queries"
  cd "$BATS_TEST_TMPDIR"
  mkdir "receiver queries" tools
  cp "$source"/{run.sh,load.sql,queries.sql} "receiver queries/"
  ln -s "$(command -v sqlite3)" tools/sqlite3

  local runner="receiver queries/run.sh" logs=$'--log \'\n.print UNEXPECTED\r.jsonl'
  cp "$source/fixtures/logs.jsonl" "$PWD/$logs"
  env PATH="$PWD/tools" view=costs /bin/bash "$runner" -- "$logs" \
    "$source/fixtures/traces.jsonl" "$source/fixtures/metrics.jsonl" > full
  jq -e '.duplicates == {"logs":2, "spans":1} and .trends[0].total == 7 and (.reviewers | length) == 2' full
  env PATH="$PWD/tools" /bin/bash "$runner" --view operations -- "$logs" > operations
  jq -e 'keys == ["duplicates","operations"] and (.operations | length) > 0' operations
  env PATH="$PWD/tools" /bin/bash "$runner" --view=plan_samples -- "$logs" > plans
  jq -e 'keys == ["duplicates","plan_samples"] and (.plan_samples | length) == 3' plans

  run env PATH="$PWD/tools" /bin/bash "$runner" --view 'logs; .print UNEXPECTED' -- "$logs"
  [ "$status" -ne 0 ]
  printf '.print UNEXPECTED\n' > malformed.jsonl
  if env PATH="$PWD/tools" /bin/bash "$runner" -- "$logs" malformed.jsonl > partial 2> error; then
    return 1
  fi
  [[ ! -s partial && -s error ]]
}
