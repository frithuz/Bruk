# Local artifact cycle

Run a deterministic subset of the planning, review and test loop in [Local feature development](../../man/workflows/local-feature.md).
The small [statechart](artifact-cycle.yaml) runs real shell commands and review gates.
A scripted provider answers the seven agent turns from [turns.json](turns.json). No
account, remote, collector, archive or audit receiver is involved.

## Run on macOS

From a [configured checkout](../../docs/building.md) with dependencies already installed,
run both the successful workflow and the missing and malformed output cases offline.

```sh
pnpm exec cargo nextest run --locked --offline -p factory-app --lib self_host::artifacts
```

For the packaged check, use the Dev bundle for this checkout. Build once with
`pnpm package` and repeat the following command whenever you want a fresh session.
If the launcher reports a stale receipt, rebuild after changing the embedded example.

```sh
pnpm test:self-host --artifacts
```

Expect `"result": "succeeded"` and `"artifacts": "passed"`. The launcher uses a temporary
home, an isolated Dev session, in-memory secrets and a local Git repository. It denies IP
networking, including loopback, in the packaged process and its children. It drives the
desktop headlessly, drops and remounts the desktop on the same saved profile twice, and
deletes the temporary home on exit. It never changes your computer's clock. The Dev check
loads the embedded chart only. Running that YAML in your own project would use your
configured agents and permissions.

## Compare a run

[expected.json](expected.json) gives the complete 17-attempt sequence, exact input and
output bindings, usage by attempt and SHA-256 digests of all 12 saved files. The short labels
stand for fresh opaque version IDs. Separate versions can have identical bytes. Match
the invocation, attempt and output name before comparing the digest. An omitted exit code
means zero. A null cost means the agent did not report a price. The two reviewer entries
use chart order regardless of completion order.

| Work | Expected result |
| --- | --- |
| Plan and review | Draft 1 → request changes. Draft 2 → approve. A desktop restart during the second review leaves both gate identities intact. |
| Parallel reviewers | Correctness identifies F1, a missing separator rule. Style suggests underscores (F2) and asks about Unicode spaces (F3). Draft 2 marks F1 fixed and F2 dismissed. F3 remains unresolved. |
| RED → GREEN | Groups 1, 2, 2 produce `Ada`, `ada`, `ada-lovelace`. Three comparisons pass. Slice 2 reopens to cover the separator criterion. Neither agent edits the baseline. |
| Final check | Both attempts consume the first and third GREEN answers. Exit 7 produces `{"passed":false,"reason":"transient"}`. Retry exits 0 with `{"passed":true,"slices":2}`. Neither attempt supplies the optional log. |
| Usage | Each turn reports 10 input and 2 output tokens. Planning costs 1,000 and 1,200 microdollars. Correctness estimates 400. Style reports no cost or model. GREEN reports 200, 300 and 500. The total is 84 tokens and 3,600 reported microdollars, including the estimate. Actual total cost is unknown. |

The check replaces the second plan in the disposable session with different valid JSON of
the same length. Both approval surfaces must refuse it. After restoration and success,
worktree cleanup removes the checkout and the exercise deletes the log folder. The next
desktop opens the approved plan and both reports from history. The check rejects copies of
the private plan markers in the saved run view, summary or events. Cleanup skips the held run,
keeps the completed files until one second before 90 days and expires them at the cutoff.
The check compares the remaining metadata and decisions with their original values.

This scenario uses canned test cases and a simulated transient failure. It edits no product
code, performs no independent validation of the suggestions and opens no pull request.
See the manual for [authoring](../../man/workflows/artifact-cycle.md) and
[reviewing](../../man/workflows/reviewing-artifacts.md) the example.

To send only the approved second plan and the passing report, run the
[packaged archive example](../native-module/archive/README.md#verify-both-exporters-in-packaged-bruk-dev).
It compares the offline package with an independent module and Langfuse using
disposable loopback receivers. For analysis without files, see the
[Collector queries](../workflow-events/queries/README.md).
