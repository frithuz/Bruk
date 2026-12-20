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
