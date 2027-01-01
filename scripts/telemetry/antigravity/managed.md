# Managed Antigravity trace coverage

Bruk shows turns, commands, delegated agents and reported usage. Native
capture is unavailable for managed Antigravity CLI 1.5.30 on Apple silicon
macOS. The [original comparison](https://plan.frithuz.dev/api/attachments/bc0dde3f-ab98-49b1-a830-7eff07a653ec/raw)
found 57 synthetic requests and zero CLI exports. No hook, trace headers
or collector configuration are needed. User provider preferences stay
in place. Request latency, retries, background usage, served model and
cost remain unknown. A selected model identifies only the configuration.

## Verification

Run `pnpm exec cargo nextest run --locked -p factory-modules managed_antigravity_acp_replay`
to replay the [137 sanitized ACP records](https://plan.frithuz.dev/api/attachments/00ede415-b982-47b7-83af-7ecf4ca07a2d/raw)
through the fake ACP transport. The capture groups 22 prompts in 19
scenarios. The test reconstructs required tool titles from retained names.
For the first tool fixture the 120 and 240 snapshots plus the final 240
count as 240. HTTP 400, repeated 429 and interruption preserve the same
uncertainty as the quoted warning, even after a normal transport stop.

We also ran a managed smoke test using the [disposable setup](README.md)
with the same CLI digest and the BRUK-552 detail kit. The test used a
temporary checkout based on `f7ebde2`, a fresh isolated home, a dummy key,
a blocking proxy, a loopback Gemini endpoint and no hooks. In the kit's
chat harness attach `host.telemetry.record("fixture")` before session
startup except in the disabled case. Configure a second trace destination
at a closed loopback port for the offline case. Place W3C context, baggage
and OTLP canaries only in the test host's inherited environment. The helper
receives only the synthetic API key and loopback routes in its test setup.

| Managed smoke case | Observed result |
| --- | --- |
| Baseline, read-only, recovered 429 | 120 each |
| Two concurrent chats | Distinct traces and conversation groups, 120 each |
| Reopen | Two traces in one conversation, 120 each |
| Lead and read-only helper | 360 and 120, one trace, one delegation |
| Command exit 0 or 7 | 352 each. Only exit 7 failed the command. Both replies succeeded. |
| Successful command then HTTP 400 | 120 incomplete |
| 400 or interrupted stream | Unknown provider outcome, no token report |
| Quoted warning | Same uncertain outcome, 120 reported |
| Cancellation | Cancelled, no token report |
| Unavailable destination | Command and reply completed with 352 |
| Disabled | Reply completed with no capture |

The detail kit returns 120 then 232 around a command. This explains the
352 in the smoke test. No tracing canaries reached the shell, MCP relay
or synthetic API. No native exports were received. Signed-in Google
behavior remains unverified. Recheck each new managed build and account
mode for isolation, ancestry or stable correlation, content controls,
drain and outage behavior before enabling native capture.
