# Can Antigravity Stop establish a failed turn?

**Keep the provider outcome uncertain when the only signals are a warning and
`end_turn`.** Do not install a hook, wait for one, or change turn status on its
authority. This conclusion covers `agy acp` 1.5.30 on Apple silicon macOS with
a synthetic Gemini API endpoint. Signed-in Google behavior is unverified.

## What we observed

[BRUK-607](https://plan.frithuz.dev/garbee/issue/BRUK-607) repeated the
[BRUK-552 comparison](https://plan.frithuz.dev/api/attachments/0d0815c1-7fd3-4860-a72b-be45a2e66cc4/raw)
with [CLI workspace hooks](https://antigravity.google/docs/hooks/?tab=cli) in
disposable repositories. The table retains the Stop reason, ACP stop and final
token total. A dash means no report. Network attempts came from the loopback
server. Neither credentials nor external accounts were needed.

| Synthetic case | ACP | Stop | Tokens |
| --- | --- | --- | --- |
| HTTP 400 | end_turn | ERROR | — |
| Interrupted response | end_turn | ERROR | — |
| 429 through exhaustion | end_turn | ERROR | — |
| 429 then recovery | end_turn | NO_TOOL_CALL | 120 |
| Successful command then HTTP 400 | end_turn | ERROR | 120 |
| Successful answer quoting the exact 400 warning | end_turn | NO_TOOL_CALL | 120 |
| Successful command then second response | end_turn | NO_TOOL_CALL | 352 |
| Cancel during generation | cancelled | — | — |
| Read-only chat | end_turn | — | 120 |
| Lead / read-only helper | end_turn each | NO_TOOL_CALL / — | 360 / 120 |
| Two overlapping chats | end_turn each | NO_TOOL_CALL each | 120 each |
| First turn / resumed turn | end_turn each | NO_TOOL_CALL each | 120 each |

With a broken hook command the 400, quote, interruption, cancellation and
recovered 429 cases still finished with the same host statuses as with a
working command. A hook can add latency. It receives the user input and can
receive errors, file paths and tool results. The sandbox hid all hooks from
both read-only cases. Keep that protection and checkout trust intact.

One pre/post invocation pair covered two requests on recovery. One pre and
no post covered nine sustained 429s. The successful command finished before the
first post-invocation. Exclude these intervals from model latency and retry
counts. Keep the 120 completed tokens after a failed follow-up as incomplete.

## Why correlation is insufficient

The two overlapping sessions had distinct conversation IDs matching ACP.
Without those IDs their retained Stop records were identical. On resume even
the conversation matched, with execution and invocation numbers restarting at
zero. The first Stop was indistinguishable from the second. A delayed event or
a duplicate could therefore stand in for a new one.

In a separate test directory we fed a copy of the diagnostic handler a
synthetic Stop with the disposable resumed conversation ID and matching
status fields. Only the handler's receipt time differed from the genuine
record. The CLI supplied no authenticated origin or Bruk turn identifier.
A private working directory can limit access, but matching session, time
window and status fields alone cannot reject fabricated input. Revisit only
with independently verified delivery bound to one live turn, replay rejection
and a way to avoid handing private content to the handler.

## Reproduction

From the repository root, check the [12 retained cases](workspace-1.5.30.json)
with the provider crate's offline example. It runs without Antigravity, an
account or a network connection.

```sh
cargo run --offline --locked -q -p factory-module-antigravity --example check_stop
```

To check another local capture, pass one file after `--`. Both the earlier
comparison and its JSON block work.

```sh
cargo run --offline --locked -q -p factory-module-antigravity --example check_stop -- details.json
cargo run --offline --locked -q -p factory-module-antigravity --example check_stop -- BRUK-552-detail-measurements.md
```

Use synthetic or sanitized data only. Supply a JSON report with `version`
`1.5.30` and the 12 cases under `workspaceHooks.cases` or `profileHooks.cases`.
For Markdown, put that report in the first fenced `json` block. Keep the
server's `modelAttempts` separate from the ordered session hooks. Keep aliases,
the ACP `open`, `stop` and `acpUsage` arrays, and every retained Stop field so
the check can compare resumed and concurrent turns. Additional scenarios in
the comparison do not count toward the totals.

The example reports 14 sessions, 28 model attempts, 12 Stop records and 1,792
reported tokens across the 12 cases. A mismatch exits with a nonzero status.
Run `pnpm exec cargo nextest run --offline --locked -p factory-module-antigravity --test check_stop`
to exercise failures, including reordered hooks and changed Stop records.

The original [synthetic replay kit](https://plan.frithuz.dev/api/attachments/73351684-8c35-4cd9-9f14-a95dd822f21e/raw)
ran on Bruk revision `8fee378` with a temporary checkout, isolated home, dummy
API key, blocking proxy and loopback endpoint. We installed hooks in each
synthetic repository and ran the sustained 429 in a separate temporary
profile. The CLI had SHA-256
`7cd27f5a70f4ac8987f71f63bd46cea9be4eb02eb7782495dce665c7b37adc11`.
