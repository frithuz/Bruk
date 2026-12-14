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

Run `python3 check_stop.py` from this directory for our 12 retained synthetic
cases. The 11 short cases and the sustained 429 ran in separate temporary
profiles. Pass the linked `BRUK-552-detail-measurements.md` as an argument
to check the earlier comparison. The JSON block alone also works.
It checks the status matrix, invocation bounds and collisions without launching
a provider.

For a fresh comparison use the
[synthetic replay kit](https://plan.frithuz.dev/api/attachments/73351684-8c35-4cd9-9f14-a95dd822f21e/raw)
on its pinned Bruk revision `8fee378`. Inspect the extracted sources and use
only the kit's temporary checkout, isolated home, dummy API key, blocking
proxy and loopback endpoint. Our run used the CLI with SHA-256
`7cd27f5a70f4ac8987f71f63bd46cea9be4eb02eb7782495dce665c7b37adc11`
copied into a disposable managed install. To repeat with the kit's installer,
keep its digest check and make these changes before running its replay.

1. Remove the call to `installhooks.py` in `replay.sh`. Before the second
   `followup.py` pass set `export WORKSPACE_HOOKS=1`. In `followup.py` after
   creating each synthetic repository, use the following. Omit the dummy
   OTLP header and use only local synthetic data.
   ```python
   if os.environ.get("WORKSPACE_HOOKS"):
       from installhooks import install
       install(repo / ".agents/hooks.json", "workspace")
   ```
2. In `hook.py` read at most 64 KiB plus one byte of stdin and discard events
   over 64 KiB. Skip any encoded diagnostic record over 2 KiB. Keep all raw
   test output private and discard the temporary directory after comparing.
3. Run `check_stop.py` on the resulting `details.json`. The kit calls the
   second sample `profileHooks` regardless of where the hooks were installed.
   Compare an isolated handler control by replaying only synthetic session
   and status fields into a separate copy of the handler. Compare the
   resulting records ignoring receipt time. Do not connect the control to a
   running session.
