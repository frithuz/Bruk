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
# Help exports workflows only. Expose a copy of the composite as a workflow
# in the fixture checkout so we can exercise its real shell commands too.
defs="$tmp/.agents/bruk"
mkdir -p "$defs/workflows" "$defs/composites"
cp .agents/bruk/workflows/pr-mergeability.yaml .agents/bruk/composites/mergeability.yaml "$defs/workflows/"
cp .agents/bruk/composites/mergeability.yaml "$defs/composites/"
"$bruk" mcp --checkout "$tmp" <"$tmp/request" >"$tmp/response" &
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

call list_workflows '{}' | jq -e 'any(.workflows[]; .canonical_id=="project/pr-mergeability" and .status=="valid")' >/dev/null
call export_workflow_json '{"id":"project/pr-mergeability","full":true}' > "$tmp/parent"
call export_workflow_json '{"id":"project/mergeability","full":true}' > "$tmp/matrix"
# The offline simulator has no project bindings. Inline the one composite
# for simulation, using the actual call's input bindings and continuation.
jq -e --slurpfile matrix "$tmp/matrix" '
  .states.reviews.invoke as $call | $matrix[0] as $child |
  select($call.src=="composite/mergeability" and $child.initial=="reviews") |
  .context += $child.context |
  .states += ($child.states | del(.done) | walk(
    if type=="object" and (.from? // "" | startswith("inputs.artifacts."))
    then .from = $call.input.artifacts.inputs[.from | split(".")[-1]].from
    elif type=="string" then gsub("[{][{] inputs.merge_base [}][}]"; $call.input.merge_base)
    else . end)) |
  .states.report.invoke.onDone[0].target = $call.onDone.target |
  .output.report = $child.output.report' "$tmp/parent" > "$tmp/chart"
draft=$(jq -nc --rawfile yaml "$tmp/chart" '{ $yaml }')
call validate_workflow "$draft" | jq -e '.valid and
  [.event_previews[].name] == ["review.snapshot_captured"] and
  (.event_previews[0].fields.snapshot.artifact_version | type == "string")' >/dev/null
call check_intake "$(jq -c '.kind="pull_request"' <<<"$draft")" | jq -e '.intake.compatible' >/dev/null
for agent in mergeability-reviewer mergeability-assessor; do
  file=".agents/bruk/agents/$agent.md"
  grep -qx 'model: gpt-6.3-astra' "$file"
  grep -qx 'sandbox: read_only' "$file"
  call validate_agent "$(jq -nc --rawfile markdown "$file" '{ $markdown }')" | jq -e '.valid' >/dev/null
done
for step in pin collect report; do
  jq -er ".states.$step.invoke.input | select(.writes == false) | .command" "$tmp/chart" > "$tmp/$step.sh"
done
for step in prepare publish; do
  jq -er ".states.$step.invoke.input | select(.writes == true) | .command" "$tmp/chart" > "$tmp/$step.sh"
done
# Only startup gets the full query. Every reviewer and downstream step uses this attempt's revision.
jq -e '(.context.query | contains("mergeable") and
    (test("mergeStateStatus|statusCheckRollup|CheckRun|StatusContext|isRequired") | not)) and
  [.. | objects | select(.input.env.QUERY?) | .id] == ["snapshot"] and
  .states.pin.invoke.onDone[0].meta.bruk.emit["review.snapshot_captured"].snapshot == "{{ steps.snapshot.artifacts.snapshot }}" and
  all(.states.prepare, .states.assess, .states.report;
    .invoke.input.artifacts.inputs.snapshot.from == "steps.snapshot.artifacts.snapshot") and
  all(.states.reviews.states[].states.review, .states.assess, .states.report, .states.publish;
    .invoke.input.artifacts.inputs.revision.from == "steps.prepare.artifacts.revision") and
  all(.states.reviews.states[].states.review;
    .invoke.input.artifacts.inputs.diff.from == "steps.prepare.artifacts.diff") and
  all(.states.assess, .states.report;
    .invoke.input.artifacts.inputs.reviews.from == "steps.collect.artifacts.reviews")' "$tmp/chart" >/dev/null
cp examples/pr-mergeability/github-review.md "$tmp/example.md"
export QUERY URL=https://github.com/example/store/pull/17 PR_KEY='#17' BASE_BRANCH=main BRUK_RUN_BRANCH=review
QUERY=$(jq -er .context.query "$tmp/chart")
export PATH="$tmp:$PATH" FIXTURE="$tmp/github.json"
cat > "$tmp/gh" <<'FAKE'
#!/bin/sh
set -eu
if test "$1 $2" = "api graphql"; then
  if test "$6" = "query=$QUERY"; then
    echo snapshot >> "$FIXTURE.reads"
    cat "$FIXTURE"
  else
    echo head >> "$FIXTURE.reads"
    test "$(printf '%s' "$6" | tr -d '[:space:]')" = 'query=queryHead($owner:String!,$repo:String!,$number:Int!){repository(owner:$owner,name:$repo){pullRequest(number:$number){headRefOid}}}'
    test "${14}" = '.data.repository.pullRequest.headRefOid'
    jq -r .head "$FIXTURE"
  fi
  # A failed read can still return plausible partial data.
  test "${MOCK_FAILURE:-}" != read || exit 1
  exit 0
fi
test "$*" = "api --hostname github.com --method POST repos/example/store/pulls/17/reviews --input -"
cat >> "$FIXTURE.requests"
test "${MOCK_FAILURE:-}" != lost || exit 75
jq -c --arg mock "${MOCK_FAILURE:-}" '
  {state:"COMMENTED",commit_id,html_url:env.LINK}
  | if $mock=="wrong" then .commit_id="d"*40
    elif $mock=="pending" then .state="PENDING"
    elif $mock=="bad-url" then .html_url |= rtrimstr("42")
    else . end' "$FIXTURE.requests"
FAKE
chmod +x "$tmp/gh"
unset GIT_DIR GIT_WORK_TREE GIT_COMMON_DIR GIT_INDEX_FILE
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ALLOW_PROTOCOL=file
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
mkdir "$tmp/pinned" "$tmp/prepared" "$tmp/lanes" "$tmp/check" "$tmp/out" "$tmp/public"
export LINK="$URL#pullrequestreview-42"
sed "s/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/$base/;s/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/$head/" \
  "$tmp/example.md" > "$tmp/expected.md"
prepare_revision() {
  PREVIOUS_HEAD="${1:-}" BRUK_INPUT_DIR="$tmp/pinned" BRUK_OUTPUT_DIR="$tmp/prepared" /bin/sh "$tmp/prepare.sh"
}
collect_reviews() {
  BRUK_INPUT_DIR="$tmp/lanes" BRUK_OUTPUT_DIR="$tmp/check" /bin/sh "$tmp/collect.sh"
}
stage_review() {
  /bin/sh "$tmp/report.sh" >/dev/null
  cp "$tmp/prepared/revision.json" "$tmp/out/review.md" "$tmp/public/"
}
publish() {
  BRUK_INPUT_DIR="$tmp/public" /bin/sh "$tmp/publish.sh"
}
jq -n --arg base "$base" --arg head "$head" --arg url "$URL" \
  '{$url,$base,$head,baseRefName:"main",mergeable:"MERGEABLE",
    reviewDecision:"APPROVED",body:"$(touch INJECTED)",state:"OPEN",isDraft:false,
    reviewThreads:{pageInfo:{hasNextPage:false},nodes:[]}}' > "$tmp/clean"

lanes='["operations","security_data","correctness","integration"]'
collect_reviews
jq -e --argjson lanes "$lanes" 'keys==($lanes|sort) and all(.[]; .==null)' "$tmp/check/reviews.json" >/dev/null
cp "$tmp/clean" "$FIXTURE"
if MOCK_FAILURE=read BRUK_OUTPUT_DIR="$tmp/pinned" /bin/sh "$tmp/pin.sh" >/dev/null; then
  echo "Accepted a failed startup read" >&2
  exit 1
fi
for change in '.state="CLOSED"' '.head="invalid"' '.baseRefName="other"'; do
  jq "$change" "$tmp/clean" > "$FIXTURE"
  if BRUK_OUTPUT_DIR="$tmp/pinned" /bin/sh "$tmp/pin.sh" >/dev/null; then
    echo "Accepted an invalid starting PR for $change" >&2
    exit 1
  fi
done
for scenario in low-risk dissent failed moved gated immediate; do
  case "$scenario" in
    low-risk|moved) merge=READY ;;
    dissent) merge=BLOCK ;;
    failed|gated|immediate) merge=HOLD ;;
  esac
  rm -f "$FIXTURE.reads" "$FIXTURE.requests"
  cp "$tmp/clean" "$FIXTURE"
  if [[ $scenario == moved ]]; then
    # Repository rules are independent of the advisory verdict.
    jq '.isDraft=true | .mergeable="CONFLICTING" | .reviewDecision="REVIEW_REQUIRED"
      | .reviewThreads.nodes=[{isResolved:false}]' "$tmp/clean" > "$FIXTURE"
  fi
  BRUK_OUTPUT_DIR="$tmp/pinned" /bin/sh "$tmp/pin.sh"
  prepare_revision | grep -qx "$base"
  grep -q 'label = Send' "$tmp/prepared/diff.txt"
  cmp "$FIXTURE" "$tmp/pinned/snapshot.json"
  if [[ $scenario == moved ]]; then
    # Target branch movement and discussion changes must not restart the review.
    jq '.base="d"*40 | .comments.nodes=[{body:"New comment"}]' "$tmp/clean" > "$FIXTURE"
    touch after-pin
  fi
  for lane in operations security_data correctness integration; do
    file="$tmp/lanes/$lane.json"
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
  collect_reviews
  cp "$tmp/pinned/snapshot.json" "$tmp/prepared/revision.json" "$tmp/check/"
  export BRUK_INPUT_DIR="$tmp/check" BRUK_OUTPUT_DIR="$tmp/out"
  assessment() {
    jq -n --arg case "$scenario" --arg base "$base" --arg head "$head" --arg merge "$1" '
      def row($rating;$conclusion): {$rating,$conclusion,reason:"Private reasoning",evidence:["C1"]};
      {$base,$head,$merge,findings:[],
       summary:"The change is reversible. Tests cover failure paths and the canary has monitoring and recovery procedures.",
       checks:{
         blast_radius:row("CLEAR";"Desktop beta testers see the new label first, then all desktop senders."),
         behavioral_complexity:row("CLEAR";"The click handler, retry behavior and permissions stay the same."),
         potential_damage:row("CLEAR";"A confusing label is reversible and changes no stored data."),
         verification_evidence:row("CLEAR";"UI tests cover retries, denied sends, fallback and old clients."),
         detectability:row("CLEAR";"The on-call team stops on a mismatch during the first hour."),
         containment_recovery:row("CLEAR";"Freeze promotion, restore the previous bundle and verify client snapshots.")},
       report:("**Merge — "+$merge+"** Private report")}
      | if $case=="gated" or $case=="immediate" then
          .summary="The canary has no assigned observer or halt threshold. Both are required before merge."
          | .checks.detectability=row("HOLD";"Before merge, the release manager must assign an observer, sign a one-hour watch plan and test an alert that stops rollout on one stale label.")
        elif $case=="dissent" then
          .summary="The retry path can send twice."
          | .checks.potential_damage=row("BLOCK";"The author must prevent duplicate sends and add a test that asserts a retry sends only once.")
        elif $case=="failed" then
          .summary="Evidence is incomplete."
          | .checks.verification_evidence=row("HOLD";"The maintainer must rerun all reviews on the current revision.")
        else . end' > "$tmp/check/assessment.json"
  }
  assessment "$merge"
  stage_review
  jq -e --arg case "$scenario" --arg merge "$merge" '
    .merge==$merge and (has("rollout") or has("freshness") | not) and (.reviewers | length)==4 and
    all(.checks[]; .rating and (has("merge") or has("rollout") | not)) and
    ((.reviewers.security_data==null)==($case=="failed"))' "$tmp/out/results.json" >/dev/null
  test "$(publish)" = "$LINK"
  test "$(cat "$FIXTURE.reads")" = $'snapshot\nhead'
  rm -f after-pin
  jq -se --arg head "$head" --rawfile body "$tmp/out/review.md" '
    . == [{event:"COMMENT",commit_id:$head,body:$body}] and
    ($body | test("Private|Simulated evidence|INJECTED|Required CI|Approvals|Git conflicts") | not)
    and ($body | split("\n") | map(select(startswith("| "))) | length)==7' "$FIXTURE.requests" >/dev/null
  if [[ $scenario == gated || $scenario == immediate ]]; then diff -u "$tmp/expected.md" "$tmp/out/review.md"; fi
  if [[ $scenario == dissent ]]; then grep -Fq '| Potential damage | BLOCK |' "$tmp/out/review.md"; fi
  if [[ $merge != READY ]]; then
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
  elif [[ $scenario == low-risk ]]; then
    # A deployment gate cannot waive missing proof, even with CLEAR labels.
    for field in potential_damage.limited_and_reversible verification_evidence.failure_paths_verified \
                 detectability.monitoring_ready containment_recovery.containment_ready containment_recovery.repair_ready; do
      jq "del(.operations.checks.$field)" "$tmp/check/reviews.json" > "$tmp/bad"
      mv "$tmp/check/reviews.json" "$tmp/original"
      mv "$tmp/bad" "$tmp/check/reviews.json"
      if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Missing $field accepted" >&2; exit 1; fi
      mv "$tmp/original" "$tmp/check/reviews.json"
    done
    # Incomplete evidence and replies for a different revision still preclude READY.
    for change in '.head="d"*40' '.base="c"*40'; do
      jq "$change" "$tmp/clean" > "$tmp/check/revision.json"
      if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Unsafe READY for $change" >&2; exit 1; fi
    done
    cp "$tmp/prepared/revision.json" "$tmp/check/"
    jq '.reviewThreads.pageInfo.hasNextPage=true' "$tmp/clean" > "$tmp/check/snapshot.json"
    if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Accepted missing evidence" >&2; exit 1; fi
    cp "$tmp/pinned/snapshot.json" "$tmp/check/"
    # Refuse injected Markdown and extra public rows.
    jq '.summary="ping @someone\n| unsafe |"' "$tmp/check/assessment.json" > "$tmp/bad"
    mv "$tmp/bad" "$tmp/check/assessment.json"
    if /bin/sh "$tmp/report.sh" >/dev/null 2>&1; then echo "Unsafe summary" >&2; exit 1; fi
    for failure in lost wrong pending bad-url; do
      rm -f "$FIXTURE.requests"
      status=0
      MOCK_FAILURE=$failure publish || status=$?
      test "$status" = 1
      jq -se 'length == 1' "$FIXTURE.requests" >/dev/null
    done
  fi

  events=$(jq -c --argjson lanes "$lanes" --arg case "$scenario" '
    def done($id;$output): {type:"completed",invoke_id:$id,attempt:1,$output};
    .inputs={pull_request:{url:env.URL,base:"main",number:17}} |
    .outcomes=[done("snapshot";{exit_code:0,artifacts:{snapshot:"pr"}}),
      done("prepare";{exit_code:0,stdout:"ancestor",artifacts:{revision:"rev",diff:"diff"}}),
      ($lanes[] | if .=="security_data" and $case=="failed"
      then {type:"failed",invoke_id:.,attempt:1,error:{message:"offline"}}
      else done(.;{artifacts:{(.):.}}) end),
      done("collect";{exit_code:0,artifacts:{reviews:"reviews"}}),
      done("assess";{artifacts:{assessment:"assessment"}}),
      done("advice";{exit_code:0,stdout:"fixture",artifacts:{results:"results",report:"report",review:"review"}}),
      done("publish";{exit_code:0,stdout:env.LINK})]' <<<"$draft")
  call simulate_workflow "$events" | jq -e --argjson lanes "$lanes" '
    .status=="completed" and .trace[0].pending[0].invoke_id=="snapshot" and
    .trace[1].pending[0].invoke_id=="prepare" and
    ([.trace[2].pending[].invoke_id]|sort)==($lanes|sort) and
    ([.trace[0:6][].pending|length]==[1,1,4,3,2,1]) and
    [.trace[6:][].pending[].invoke_id]==["collect","assess","advice","publish"]' >/dev/null
  printf '%-12s Merge %s\n' "$scenario" "$merge"
done
# A rejected report retries the assessor on the same revision.
retry=$(jq -c '
  .outcomes = .outcomes[:-1] + (.outcomes[-3:-1] | map(.attempt=2)) + .outcomes[-1:]
  | .outcomes[-4].output={exit_code:1}' <<<"$events")
call simulate_workflow "$retry" | jq -e '
  .status=="completed" and
  [.trace[6:][].pending[].invoke_id]==["collect","assess","advice","assess","advice","publish"]' >/dev/null
exhausted=$(jq -c '.outcomes[-2].output={exit_code:1} | .outcomes |= .[:-1]' <<<"$retry")
call simulate_workflow "$exhausted" | jq -e '
  .status=="failed" and [.trace[6:][].pending[].invoke_id]==["collect","assess","advice","assess","advice"]' >/dev/null
for outcome in nonzero unreadable failed empty wrong-pr; do
  failure=$(jq -c --arg outcome "$outcome" '
    .outcomes[-1] |= if $outcome=="failed" then
      {type:"failed",invoke_id:"publish",attempt:1,error:{message:"unknown result"}}
      elif $outcome=="unreadable" then .output={exit_code:74}
      elif $outcome=="empty" then .output={exit_code:0,stdout:""}
      elif $outcome=="wrong-pr" then .output={exit_code:0,stdout:"https://github.com/example/store/pull/18#pullrequestreview-42"}
      else .output={exit_code:1} end' <<<"$events")
  call simulate_workflow "$failure" | jq -e '
    .status=="failed" and [.trace[].pending[] | select(.invoke_id=="publish") | .attempt]==[1]' >/dev/null
done
# Every changed source SHA needs a new checkout, four reviewers and a new report.
for result in completed failed; do
  changes=$(jq -c --arg result "$result" --arg head "$head" '
    .outcomes[1:] as $round |
    .outcomes = [.outcomes[0], (range(1;4) as $n | $round[] |
      .attempt=$n | if .invoke_id=="publish" and ($n<3 or $result=="failed")
      then .output={exit_code:75,stdout:$head} else . end)]' <<<"$events")
  call simulate_workflow "$changes" | jq -e --arg result "$result" --argjson lanes "$lanes" '
    [.trace[].pending[]] as $pending |
    .status==$result and
    [$pending[] | select(.invoke_id=="snapshot") | .attempt]==[1] and
    all(($lanes+["prepare","collect","assess","advice","publish"])[]; . as $id |
      [$pending[] | select(.invoke_id==$id) | .attempt] | unique == [1,2,3])' >/dev/null
done
echo "Verified the three-attempt limit and full review loop."

# Exercise the real shell steps against a file-only origin with a GitHub PR ref.
# The last fixture left a valid first-attempt review ready for publication.
rm -f "$FIXTURE.requests" "$FIXTURE.reads"
git clone -q --no-local "$tmp/repo" "$tmp/author"
git -C "$tmp/author" config user.name Fixture
git -C "$tmp/author" config user.email fixture@example.org
git -C "$tmp/author" switch -q -c change "$head"
git -C "$tmp/author" branch -f main "$base"
git config "url.file://$tmp/author.insteadOf" git@github.com:example/store.git
for bad in null '"not-a-sha"'; do
  jq ".head=$bad" "$tmp/clean" > "$FIXTURE"
  status=0
  publish || status=$?
  test "$status" = 74
  test ! -e "$FIXTURE.requests"
done
cp "$tmp/clean" "$FIXTURE"
status=0
MOCK_FAILURE=read publish || status=$?
test "$status" = 74
test ! -e "$FIXTURE.requests"
for push in advance rewrite; do
  if [[ $push == rewrite ]]; then git -C "$tmp/author" switch -q -c rewritten "$base"; fi
  echo "label = $push" > "$tmp/author/ui.txt"
  git -C "$tmp/author" add ui.txt
  git -C "$tmp/author" commit -qm "$push"
  next=$(git -C "$tmp/author" rev-parse HEAD)
  git -C "$tmp/author" update-ref refs/pull/17/head "$next"
  jq --arg next "$next" '.head=$next' "$tmp/clean" > "$FIXTURE"
  status=0
  previous=$(publish 2>"$tmp/moved") || status=$?
  test "$status" = 75
  test "$previous" = "$head"
  grep -Fq "PR source changed from $head to $next" "$tmp/moved"
  test ! -e "$FIXTURE.requests"
  if BRUK_RUN_BRANCH=main prepare_revision "$previous" >/dev/null; then echo "Replaced another branch" >&2; exit 1; fi
  if prepare_revision "$next" >/dev/null; then echo "Replaced an unexpected commit" >&2; exit 1; fi
  touch local-edit
  if prepare_revision "$previous" >/dev/null; then echo "Overwrote a dirty checkout" >&2; exit 1; fi
  rm local-edit
  prepare_revision "$previous" | grep -qx "$base"
  test "$(git rev-parse HEAD)" = "$next"
  test "$(git branch --show-current)" = review
  test -z "$(git for-each-ref refs/bruk/review)"
  grep -qx "label = $push" ui.txt
  grep -qx "+label = $push" "$tmp/prepared/diff.txt"
  jq -e --arg next "$next" --arg base "$base" '.head==$next and .base==$base' "$tmp/prepared/revision.json" >/dev/null
  cp "$tmp/prepared/revision.json" "$tmp/check/"
  if /bin/sh "$tmp/report.sh" >/dev/null; then echo "Reused an older assessment" >&2; exit 1; fi
  head=$next
  for file in "$tmp/lanes"/*.json; do
    jq --arg head "$head" '.head=$head' "$file" > "$tmp/updated"
    mv "$tmp/updated" "$file"
  done
  collect_reviews
  assessment "$merge"
  stage_review
done
test "$(publish)" = "$LINK"
jq -se --arg head "$head" 'length==1 and .[0].commit_id==$head and (.[0].body|contains($head))' "$FIXTURE.requests" >/dev/null
test "$(git -C "$tmp/repo" rev-parse HEAD)" = "$(jq -r .head "$tmp/clean")"
echo "Verified a push and force-push, then one comment on the stable source commit."
test ! -e INJECTED && test -z "$(git status --porcelain)" || exit 1
exec 3>&- 4<&-
wait "$pid"
