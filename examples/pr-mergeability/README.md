# PR mergeability matrix

[Run the workflow](../../.agents/bruk/workflows/pr-mergeability.yaml) to get
one **Merge** recommendation for a GitHub.com PR. **READY** means the
reviewers found the change ready to deploy, even when a manual promotion
or feature flag controls exposure.

This is an independent assessment of the PR's source commit. If that commit
changes during review, Bruk starts another review, up to three attempts total.
Changes to the target branch alone never restart a review.
The repository handles CI, draft status, Git conflicts, approvals and thread
resolution. Reviewers investigate concerns raised in discussion and inspect
code and test assertions for defects and missing coverage. A READY
recommendation leaves all repository requirements in effect.

The workflow submits **one GitHub comment review** with the reasons, reviewed
SHAs and a six-row table of final ratings and conclusions. It publishes
READY, HOLD and BLOCK as advisory feedback.
It never approves, requests changes, changes code, merges or deploys.
Compare the [GitHub review](github-review.md) with the [full local report](sample.md)
for the same fictional release gate.

## Run in Bruk

1. Use a trusted project checkout with a single GitHub.com SSH or HTTPS
   `origin`. Enable a GitHub PR source and the Codex provider. Check the
   signed-in provider offers `gpt-6.3-astra`. Allow at least four simultaneous
   steps for concurrent reviews.
2. Put Git, authenticated GitHub CLI and jq on the project's PATH. The CLI
   needs read access to the evidence and **Pull requests — write** to
   [submit a review](https://docs.github.com/en/rest/pulls/reviews#create-a-review-for-a-pull-request).
   The account used by `gh` authors the review. Bruk keeps its own GitHub
   token private. See [shell credentials](../../man/projects/environment.md#git-and-github-in-shell-steps).
3. In **Workflows**, reload definitions, select **PR mergeability matrix**,
   choose **Run…** and select the required **pull_request**.
4. On success, follow `review_url` to the submitted review. A successful
   run means GitHub confirmed the comment. The merge recommendation may
   still be HOLD or BLOCK.
5. Open **Return the Markdown report and original JSON reviews** in run
   history for `report.md`, `results.json` and the public body `review.md`.
   Saved reports remain available there if publication fails. On success
   the chart also returns the full Markdown in `report` and the JSON artifact
   version in `results_file`.

## How the review works

Bruk checks out the PR head in an isolated worktree. The opening step
checks the selected PR and base branch and saves `snapshot.json` once.
It provides the description, linked issues and discussion for the whole
run. Only fixed shell commands from the trusted chart run outside the agent
sandbox.

The opening step produces the snapshot in the [workflow trace](../../man/costs/opentelemetry.md#follow-a-run).
With [Langfuse artifact links](../../man/costs/langfuse.md#open-files-from-a-trace)
enabled, the trace can link to that version. The optional
[OpenTelemetry log event](../../man/workflows/events.md) `review.snapshot_captured`
references the snapshot's artifact version on a successful pin. The event
contains no PR text. Artifact publishing and event delivery each require
separate configuration.

For each attempt, Bruk verifies the clean run branch, records the exact
base and head in `revision.json` and builds `diff.txt` from the merge base.
Reviewers use those SHAs even if the initial snapshot lists older commits.

Bruk starts four independent read-only [reviewer](../../.agents/bruk/agents/mergeability-reviewer.md)
sessions using GPT-6.3 Astra. Each gets its own copy of the same evidence and
access to the head checkout. Each produces a private JSON reply. The all-lane
join waits for every lane. An unavailable lane contributes a missing file so
its siblings' blockers survive the join.

Bruk combines the replies locally in `reviews.json`. A separate read-only
[Astra assessor](../../.agents/bruk/agents/mergeability-assessor.md) reconciles
the reviews for that revision, groups duplicates, preserves
dissent and writes the report.
The report step uses jq to attach the original replies and reject READY for
incomplete evidence, missing reviews or missing deployment safeguards.
Any blocker wins. Otherwise, an outstanding hold prevents READY. If the
report fails validation, the assessor gets one retry with the same inputs.
That correction does not consume another full review attempt.

The JSON uses `merge` for the single verdict and `summary` for its decisive
reason. It includes `base`, `head`, `checks`, `findings` and
`reviewers`. Each `checks.<check>.rating` gives the final rating. Find each
independent assessment at `reviewers.<lane>.checks.<check>`. A null lane
means its review was unavailable.

## Before Implement Feature pushes

[Implement Feature](../../.agents/bruk/workflows/implement-feature.yaml) uses
the [same four reviewers and assessor](../../.agents/bruk/composites/mergeability.yaml)
after refactoring and workspace verification. Each round compares the base
commit with a Git tree of the local changes, including new files. Reviewers
get the issue requirements and test evidence. No GitHub review is posted.

READY ends the loop. On HOLD or BLOCK, the [fixer](../../.agents/bruk/agents/mergeability-fixer.md)
gets the findings and the earlier assessments and fixes from this run.
It looks for recurring issues, tries safe fixes and records what still needs
human judgment. Reviewers start fresh each round. If no safe fix remains,
the fixer leaves the tested tree unchanged and the loop ends early.

Bruk runs at most **three review and fix rounds**. Every edit needs focused
tests and another successful workspace check, including fixes in round three.
The PR author summarizes outstanding risks and any fixes made since the last
review. The publisher checks the sealed tree and its parent before pushing.
The separate three-attempt limit below applies only to a moving PR source.

## GitHub submission

Only the final shell step can submit the review. It uses the selected PR,
the pinned head as `commit_id` and the fixed event `COMMENT`. The public
table shows one final rating and one short conclusion per check.
The per-reviewer matrix, evidence, dissent and findings stay in Bruk.

Immediately before posting, Bruk asks GitHub only for `headRefOid`, the
commit at the tip of the PR source branch. A change to the target branch,
discussion, approvals or CI leaves the review in place.

If the source commit changed, Bruk keeps the report local, fetches the PR
ref and target branch from `origin`, and updates only the run's isolated
branch. It rebuilds the diff and reruns all four reviewers and the assessor.
If the source moves again during the third attempt, or GitHub cannot
confirm the head, the run stops without posting. A push can still race the
POST, so the request always specifies the exact reviewed commit.

The workflow sets `review_status` to `submitted` and records `review_url` only
when GitHub returns a commented review on the pinned head with a review URL
for this PR. Otherwise the run fails without repeating the POST. Check the
PR review history before rerunning. A new run can submit another review.

## Reassess changes

Start a fresh run for a push after publication or to include newer
discussion, findings or mitigations in the starting snapshot. Keep
previous conclusions out of the new review. To compare two completed reviews
of the same PR, save their reports as `before.md` and `after.md` and run

```sh
diff -u before.md after.md
```

## Verify offline

From the trusted project root, run

```sh
bash examples/pr-mergeability/verify.sh
```

The default Bruk executable is `/Applications/Bruk.app/Contents/MacOS/Bruk`.
Set `BRUK_MCP_EXE` to use another build. The exercise uses Bruk Help to
validate the workflow, intake and agents and simulate the chart. It also
runs the chart's shell commands in a temporary repository with a fake
`gh`. Reviewer replies and assessor verdicts are scripted. Each unsafe
fixture also tries an incorrect READY and expects rejection. The tests
check the startup snapshot event, a target branch update, a source push
and force-push, and the three-attempt limit. They also cover the exact
request and sample body, private-field exclusion and ambiguous GitHub responses.

| Fixture | Merge |
|---|---|
| Low-risk change | READY |
| Target branch and discussion change | READY on the first attempt |
| One dissenting blocker | BLOCK |
| Failed reviewer | HOLD |
| Separate gate, missing monitoring | HOLD |
| Immediate exposure, missing monitoring | HOLD |

## Limits

- The exercise does not call GitHub or a model. Bruk reports four possible
  missing-input warnings for the intentionally optional reviewer files.
  The assessor applies the detailed decision rules. The consistency checks
  cannot establish whether a citation actually supports a judgment.
- The snapshot includes up to 100 reviews, comments, threads and
  incoming references each, 20 comments per thread and 25 closing issues.
  Reviewers inspect direct mentions as claims. Links in PR text are never
  followed automatically. Partial evidence or an unverified dependency
  requires HOLD. Each lane's JSON reply is capped at 64 KiB.
- Codex can run local reads through its command sandbox. Its tool list
  cannot independently restrict shell commands. The preparation step refuses
  repository rules and proposed Codex configuration changes because
  [Codex can still load repository settings](../../man/agents/openai-codex.md#sessions).
  Use a trusted host and keep sandbox escapes disabled.
- A provider startup hold may need operator intervention. A failed pin or
  unusable assessment stops with HOLD. Check the run
  artifacts and start a new review. Advice covers the SHAs shown in the
  report. It never locks a branch or enforces a release gate.
