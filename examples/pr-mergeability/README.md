# PR mergeability matrix

[Run the workflow](../../.agents/bruk/workflows/pr-mergeability.yaml) to get
one **Merge** recommendation for a GitHub.com PR. **READY means ready
to deploy.** Every deployment prerequisite applies before merge, even
when a manual promotion or feature flag controls exposure.

For a current, open PR the workflow submits **one GitHub comment review**
with the reasons, reviewed SHAs, Git conflicts, required CI, approvals and
a six-row table of final ratings and conclusions. It publishes READY, HOLD
and BLOCK as advisory feedback.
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
4. Follow `review_url` when `review_status` is `submitted`. A `skipped`
   result means the PR was closed, stale or unverifiable. Check the tips
   and evidence before starting a new run.
5. Open **Return the Markdown report and original JSON reviews** in run
   history for `report.md`, `results.json` and the public body `review.md`.
   The chart returns the full Markdown in `report` and the JSON artifact
   version in `results_file`.

## How the review works

Bruk checks out the isolated PR head. The pin step checks the selected PR
and base branch against GitHub, verifies the clean local head and saves the
Git merge-base diff and GitHub snapshot. Only fixed shell commands from the
trusted chart run outside the agent sandbox.

Bruk starts four independent read-only [reviewer](../../.agents/bruk/agents/mergeability-reviewer.md)
sessions using GPT-6.3 Astra. Each gets its own copy of the same evidence and
access to the head checkout. Each produces a private JSON reply. The all-lane
join waits for every lane. An unavailable lane contributes a missing file so
its siblings' blockers survive the join.

The next step reads GitHub again and checks the worktree. A separate read-only
[Astra assessor](../../.agents/bruk/agents/mergeability-assessor.md) reconciles
the evidence, applies BLOCK before HOLD, groups duplicates, preserves dissent
and writes the report. The report step uses jq to check consistency and
attach the original replies. It rejects READY for stale evidence, missing
reviews, unresolved prerequisites or missing deployment safeguards. Any
blocker wins. Otherwise, an outstanding hold prevents READY.

The JSON uses `merge` for the single verdict and `summary` for its decisive
reason. It includes `base`, `head`, `freshness`, `checks`, `findings` and
`reviewers`. Each `checks.<check>.rating` gives the final rating. Find each
independent assessment at `reviewers.<lane>.checks.<check>`. A null lane
means its review was unavailable.

## GitHub submission

Only the final shell step can submit the review. It uses the selected PR,
the pinned head as `commit_id` and the fixed event `COMMENT`. The public
table shows one final rating and one short conclusion per check.
The per-reviewer matrix, evidence, dissent and findings stay in Bruk.

Immediately before submission the workflow checks the checkout and compares
the live PR, both SHAs and GitHub evidence with the original snapshot.
A rejected report or late change allows one refresh and reassessment of the
same pinned reviews. Stale results stay local and cannot return READY. A
push can still race the final request, so check the SHAs on the review.

The workflow checks the returned review state, commit and URL. If it cannot
confirm submission, the run fails without repeating the POST. Check the PR
review history before rerunning. A new run can submit another review.

## Reassess changes

Start a fresh run after a push, CI change, new finding or mitigation. Keep
previous conclusions out of the new review. The assessor highlights changes
between the pinned snapshot and recheck. To compare two completed reviews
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
check the exact request and sample body, private-field exclusion, stale
suppression, changed evidence and ambiguous GitHub responses.

| Fixture | Merge |
|---|---|
| Low-risk change | READY |
| One dissenting blocker | BLOCK |
| Failed reviewer | HOLD |
| Stale revision | HOLD |
| Separate gate, missing monitoring | HOLD |
| Immediate exposure, missing monitoring | HOLD |

## Limits

- The exercise does not call GitHub or a model. Bruk reports four possible
  missing-input warnings for the intentionally optional reviewer files.
  The assessor applies the detailed decision rules. The consistency checks
  cannot establish whether a citation actually supports a judgment.
- The snapshot includes up to 100 checks, reviews, comments, threads and
  incoming references each, 20 comments per thread and 25 closing issues.
  Reviewers inspect direct mentions as claims. Links in PR text are never
  followed automatically. Partial evidence or an unverified dependency
  requires HOLD. Each lane's JSON reply is capped at 64 KiB.
- Codex can run local reads through its command sandbox. Its tool list
  cannot independently restrict shell commands. The pin step refuses
  repository rules and proposed Codex configuration changes because
  [Codex can still load repository settings](../../man/agents/openai-codex.md#sessions).
  Use a trusted host and keep sandbox escapes disabled.
- A provider startup hold may need operator intervention. A failed pin or
  unusable assessment stops with HOLD. Check the run
  artifacts and start a new review. Advice covers only the last verified
  revision and evidence. It never locks a branch or enforces a release gate.
