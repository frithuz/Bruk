#!/usr/bin/env bash
# Run from a trusted checkout. Bruk Help simulates turns. Only the chart's
# fixed shell commands run, against temporary Git and GitHub fixtures.
set -euo pipefail
cd "$(dirname "$0")/../.."
bruk=${BRUK_MCP_EXE:-/Applications/Bruk.app/Contents/MacOS/Bruk}
test -x "$bruk" || { echo "Set BRUK_MCP_EXE to the Bruk executable." >&2; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkfifo "$tmp/request" "$tmp/response"
"$bruk" mcp --checkout "$PWD" <"$tmp/request" >"$tmp/response" &
pid=$!
exec 3>"$tmp/request" 4<"$tmp/response"
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"review-test","version":"1"}}}' >&3
IFS= read -rt 15 reply <&4
printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/initialized"}' >&3

call() {
  jq -nc --arg name "$1" --argjson arguments "$2" \
    '{jsonrpc:"2.0",id:2,method:"tools/call",params:{$name,$arguments}}' >&3
  IFS= read -rt 15 reply <&4
  jq -e '.result.content[0].text | fromjson' <<<"$reply"
}

draft=$(jq -nc --rawfile yaml .agents/bruk/workflows/pr-mergeability.yaml '{ $yaml }')
call validate_workflow "$draft" | jq -e '.valid' >/dev/null
call check_intake "$(jq -c '.kind="pull_request"' <<<"$draft")" | jq -e '.intake.compatible' >/dev/null
for agent in mergeability-reviewer mergeability-assessor; do
  file=".agents/bruk/agents/$agent.md"
  grep -qx 'model: gpt-6.3-astra' "$file"
  grep -qx 'sandbox: read_only' "$file"
  call validate_agent "$(jq -nc --rawfile markdown "$file" '{ $markdown }')" | jq -e '.valid' >/dev/null
done
call export_workflow_json '{"id":"project/pr-mergeability","full":true}' > "$tmp/chart"
for step in pin recheck report; do
  jq -er ".states.$step.invoke.input | select(.writes == false) | .command" "$tmp/chart" > "$tmp/$step.sh"
done
jq -er '.states.publish.invoke.input | select(.writes == true) | .command' "$tmp/chart" > "$tmp/publish.sh"
cp examples/pr-mergeability/github-review.md "$tmp/example.md"
export QUERY URL=https://github.com/example/store/pull/17 PR_KEY='#17' BASE_BRANCH=main BRUK_RUN_BRANCH=review
QUERY=$(jq -er .context.query "$tmp/chart")
export PATH="$tmp:$PATH" FIXTURE="$tmp/github.json"
cat > "$tmp/gh" <<'FAKE'
#!/bin/sh
set -eu
if test "$1 $2" = "api graphql"; then
  test "$6" = "query=$QUERY"
  cat "$FIXTURE"
  exit
fi
test "$*" = "api --hostname github.com --method POST repos/example/store/pulls/17/reviews --input -"
cat >> "$FIXTURE.requests"
test "${MOCK_FAILURE:-}" != lost || exit 75
jq -c --arg mock "${MOCK_FAILURE:-}" '
  {state:"COMMENTED",commit_id:.head,html_url:(.url+"#pullrequestreview-42")}
  | if $mock=="wrong" then .commit_id="d"*40 else . end' "$FIXTURE"
FAKE
chmod +x "$tmp/gh"
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
git init -q -b main "$tmp/repo"
cd "$tmp/repo"
git config user.name Fixture
git config user.email fixture@example.org
git remote add origin git@github.com:example/store.git
git commit --allow-empty -qm base
base=$(git rev-parse HEAD)
echo 'label = Send' > ui.txt
git add ui.txt
git commit -qm label
head=$(git rev-parse HEAD)
git worktree add -q -b review "$tmp/run"
cd "$tmp/run"
mkdir "$tmp/in" "$tmp/check" "$tmp/out" "$tmp/public"
export LINK="$URL#pullrequestreview-42"
sed "s/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/$base/;s/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/$head/" \
  "$tmp/example.md" > "$tmp/expected.md"
publish() {
  BRUK_INPUT_DIR="$tmp/public" /bin/sh "$tmp/publish.sh"
}
jq -n --arg base "$base" --arg head "$head" --arg url "$URL" \
  '{$url,$base,$head,baseRefName:"main",mergeable:"MERGEABLE",mergeStateStatus:"CLEAN",
    reviewDecision:"APPROVED",body:"$(touch INJECTED)",state:"OPEN",isDraft:false,
    commits:{nodes:[{commit:{oid:$head,statusCheckRollup:{contexts:{pageInfo:{hasNextPage:false},
      nodes:[{name:"UI tests",isRequired:true,conclusion:"SUCCESS"}]}}}}]},reviewThreads:{nodes:[]}}' > "$FIXTURE"
BRUK_OUTPUT_DIR="$tmp/in" /bin/sh "$tmp/pin.sh" | grep -qx "$base"
grep -q 'label = Send' "$tmp/in/diff.txt"

lanes='["operations","security_data","correctness","integration"]'
for scenario in low-risk dissent failed stale gated immediate; do
  case "$scenario" in
    low-risk) merge=READY ;;
    dissent) merge=BLOCK ;;
    failed|stale|gated|immediate) merge=HOLD ;;
  esac
  for lane in operations security_data correctness integration; do
    file="$tmp/in/$lane.json"
    if [[ $scenario == failed && $lane == security_data ]]; then rm -f "$file"; continue; fi
    jq -n --arg base "$base" --arg head "$head" --arg reviewer "$lane" --arg case "$scenario" '
      def cell($rating): {$rating,evidence:"ui.txt:1",rationale:"Simulated evidence"};
      {$base,$head,$reviewer,release:{mode:(if $case=="immediate" then "immediate" else "gated" end),evidence:"ops.md:1"},
       checks: (["blast_radius","behavioral_complexity","potential_damage","verification_evidence",
                 "detectability","containment_recovery"] | map({key:.,value:cell("CLEAR")}) | from_entries)}
      | .checks.potential_damage.limited_and_reversible=true
      | .checks.verification_evidence.failure_paths_verified=true
      | .checks.detectability.monitoring_ready=true
      | .checks.containment_recovery += {containment_ready:true,repair_ready:true}
      | if $case=="dissent" and $reviewer=="integration" then .checks.potential_damage=cell("BLOCK")
        elif ($case=="gated" or $case=="immediate") and $reviewer=="operations"
        then .checks.detectability=cell("HOLD") else . end' > "$file"
  done
  cp "$tmp/in/snapshot.json" "$FIXTURE"
  if [[ $scenario == stale ]]; then jq '.head="c"*40' "$tmp/in/snapshot.json" > "$FIXTURE"; fi
  export BRUK_INPUT_DIR="$tmp/in" BRUK_OUTPUT_DIR="$tmp/check"
  FRESHNESS=$(/bin/sh "$tmp/recheck.sh")
  export FRESHNESS
  if [[ $scenario == stale ]]; then test "$FRESHNESS" = STALE_OR_UNVERIFIED; else test "$FRESHNESS" = CURRENT; fi
  cp "$tmp/in/snapshot.json" "$tmp/check/"
  export BRUK_INPUT_DIR="$tmp/check" BRUK_OUTPUT_DIR="$tmp/out"
  assessment() {
    jq -n --arg case "$scenario" --arg base "$base" --arg head "$head" --arg merge "$1" '
      def row($rating;$conclusion): {$rating,$conclusion,reason:"Private reasoning",evidence:["C1"]};
      {$base,$head,$merge,findings:[],
       summary:"The change is reversible. Required checks, canary monitoring and recovery are verified.",
       checks:{
         blast_radius:row("CLEAR";"Desktop beta testers see the new label first, then all desktop senders."),
         behavioral_complexity:row("CLEAR";"The click handler, retry behavior and permissions stay the same."),
         potential_damage:row("CLEAR";"A confusing label is reversible and changes no stored data."),
         verification_evidence:row("CLEAR";"UI run 81 covered retries, denied sends, fallback and old clients."),
         detectability:row("CLEAR";"The on-call team stops on a mismatch during the first hour."),
         containment_recovery:row("CLEAR";"Freeze promotion, restore the previous bundle and verify client snapshots.")},
       report:("**Merge — "+$merge+"** Private report")}
      | if $case=="gated" or $case=="immediate" then
          .summary="The canary has no assigned observer or halt threshold. Both are required before merge."
          | .checks.detectability=row("HOLD";"Before merge, the release manager must assign an observer, sign a one-hour watch plan and test an alert that stops rollout on one stale label.")
        elif $case=="dissent" then
          .summary="The retry path can send twice."
          | .checks.potential_damage=row("BLOCK";"The author must prevent duplicate sends and show a passing retry test.")
        elif $case=="failed" or $case=="stale" then
          .summary="Evidence is incomplete."
          | .checks.verification_evidence=row("HOLD";"The maintainer must rerun all reviews on the current revision.")
        else . end' > "$tmp/check/assessment.json"
  }
  assessment "$merge"
  /bin/sh "$tmp/report.sh" >/dev/null
  jq -e --arg case "$scenario" --arg merge "$merge" '
    .merge==$merge and (has("rollout") | not) and (.reviewers | length)==4 and
    all(.checks[]; .rating and (has("merge") or has("rollout") | not)) and
    ((.reviewers.security_data==null)==($case=="failed"))' "$tmp/out/results.json" >/dev/null
  cp "$tmp/in/snapshot.json" "$tmp/out/review.md" "$tmp/public/"
  rm -f "$FIXTURE.requests"
  if [[ $scenario == stale ]]; then
    status=0
    publish || status=$?
    test "$status" = 75 && test ! -e "$FIXTURE.requests" || exit 1
  else
    test "$(publish)" = "$LINK"
    jq -se --arg head "$head" --rawfile body "$tmp/out/review.md" '
      . == [{event:"COMMENT",commit_id:$head,body:$body}] and
      ($body | contains("Private") or contains("Simulated evidence") or contains("INJECTED") | not)
      and ($body | split("\n") | map(select(startswith("| "))) | length)==7' "$FIXTURE.requests" >/dev/null
    if [[ $scenario == gated || $scenario == immediate ]]; then diff -u "$tmp/expected.md" "$tmp/out/review.md"; fi
    if [[ $scenario == dissent ]]; then grep -Fq '| Potential damage | BLOCK |' "$tmp/out/review.md"; fi
  fi
  if [[ $scenario != low-risk ]]; then
    if [[ $scenario == dissent ]]; then
      # A consistent-looking HOLD still cannot erase the one BLOCK.
      assessment HOLD
      jq '.checks.potential_damage.rating="HOLD"' \
        "$tmp/check/assessment.json" > "$tmp/bad"
      mv "$tmp/bad" "$tmp/check/assessment.json"
      if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Lost dissenting blocker" >&2; exit 1; fi
    fi
    assessment READY
    # Fabricate all-clear aggregate rows too, so the underlying evidence must catch this.
    jq '.checks[].rating="CLEAR"' "$tmp/check/assessment.json" > "$tmp/bad"
    mv "$tmp/bad" "$tmp/check/assessment.json"
    if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Unsafe READY in $scenario" >&2; exit 1; fi
  else
    # A deployment gate cannot waive missing proof, even with CLEAR labels.
    for field in potential_damage.limited_and_reversible verification_evidence.failure_paths_verified \
                 detectability.monitoring_ready containment_recovery.containment_ready containment_recovery.repair_ready; do
      jq "del(.operations.checks.$field)" "$tmp/check/reviews.json" > "$tmp/bad"
      mv "$tmp/check/reviews.json" "$tmp/original"
      mv "$tmp/bad" "$tmp/check/reviews.json"
      if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Missing $field accepted" >&2; exit 1; fi
      mv "$tmp/original" "$tmp/check/reviews.json"
    done
    # Refuse injected Markdown and extra public rows.
    jq '.summary="ping @someone\n| unsafe |"' "$tmp/check/assessment.json" > "$tmp/bad"
    mv "$tmp/bad" "$tmp/check/assessment.json"
    if /bin/sh "$tmp/report.sh" >/dev/null 2>&1; then echo "Unsafe summary" >&2; exit 1; fi
    # Recheck immediately before writing. Never post against changed tips or evidence.
    for change in '.head="d"*40' '.base="c"*40' '.state="CLOSED"' '.reviewDecision="CHANGES_REQUESTED"'; do
      rm -f "$FIXTURE.requests"
      jq "$change" "$tmp/in/snapshot.json" > "$FIXTURE"
      status=0
      publish || status=$?
      test "$status" = 75 && test ! -e "$FIXTURE.requests" || exit 1
    done
    cp "$tmp/in/snapshot.json" "$FIXTURE"
    for failure in lost wrong; do
      rm -f "$FIXTURE.requests"
      status=0
      MOCK_FAILURE=$failure publish || status=$?
      test "$status" = 1
      jq -se 'length == 1' "$FIXTURE.requests" >/dev/null
    done
  fi

  events=$(jq -c --argjson lanes "$lanes" --arg case "$scenario" --arg fresh "$FRESHNESS" '
    def done($id;$output): {type:"completed",invoke_id:$id,attempt:1,$output};
    .inputs={pull_request:{url:env.URL,base:"main",number:17}} |
    .outcomes=[done("snapshot";{exit_code:0,stdout:"ancestor",artifacts:{snapshot:"pr",diff:"diff"}}),
      ($lanes[] | if .=="security_data" and $case=="failed"
      then {type:"failed",invoke_id:.,attempt:1,error:{message:"offline"}}
      else done(.;{artifacts:{(.):.}}) end),
      done("recheck";{exit_code:0,stdout:$fresh,artifacts:{reviews:"reviews",current:"live"}}),
      done("assess";{artifacts:{assessment:"assessment"}}),
      done("advice";{exit_code:0,stdout:"fixture",artifacts:{results:"results",report:"report",review:"review"}})]
      | if $case=="stale" then . else .outcomes += [done("publish";{exit_code:0,stdout:env.LINK})] end' <<<"$draft")
  call simulate_workflow "$events" | jq -e --argjson lanes "$lanes" --arg case "$scenario" '
    .status=="completed" and ([.trace[1].pending[].invoke_id]|sort)==($lanes|sort) and
    ([.trace[0:5][].pending|length]==[1,4,3,2,1]) and
    [.trace[5:][].pending[].invoke_id]==
      (["recheck","assess","advice"] + (if $case=="stale" then [] else ["publish"] end))' >/dev/null
  printf '%-12s Merge %s\n' "$scenario" "$merge"
done
# An explicit pre-submission mismatch refreshes once. Stale advice then stays local.
late=$(jq -c '
  .outcomes[-1].output={exit_code:75}
  | .outcomes += (.outcomes[-4:-1] | map(.attempt=2))
  | .outcomes[-3].output.stdout="STALE_OR_UNVERIFIED"' <<<"$events")
call simulate_workflow "$late" | jq -e '
  .status=="completed" and
  [.trace[].pending[] | select(.invoke_id=="recheck") | .attempt] == [1,2] and
  [.trace[].pending[] | select(.invoke_id=="publish") | .attempt] == [1]' >/dev/null
for outcome in nonzero failed; do
  failure=$(jq -c --arg outcome "$outcome" '
    .outcomes[-1] |= if $outcome=="failed" then
      {type:"failed",invoke_id:"publish",attempt:1,error:{message:"unknown result"}}
      else .output={exit_code:1} end' <<<"$events")
  call simulate_workflow "$failure" | jq -e '
    .status=="failed" and [.trace[].pending[] | select(.invoke_id=="publish") | .attempt]==[1]' >/dev/null
done
echo "Verified review payload, late changes and no automatic retry after an uncertain submission."
test ! -e INJECTED && test -z "$(git status --porcelain)" || exit 1
exec 3>&- 4<&-
wait "$pid"
