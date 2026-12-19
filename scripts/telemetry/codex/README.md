# Codex managed launch replay

On 14 December 2026 an isolated macOS arm64 profile ran the Bruk chat and MCP relay
against the BRUK-551 loopback Responses fixture. The installer used its pinned npm
lock with Node 26.15.0, codex-acp 2.14.1 and Codex 0.177.4. Both executable digests
matched the study. The disposable checkout supplied only the synthetic model
provider and local OTLP destination. The product generated the context, startup
configuration and native receiver. No model account or paid calls were involved.

Use the [BRUK-551 replay kit](https://plan.frithuz.dev/api/attachments/c13243e4-a772-4481-9a7f-5985087e686f/raw)
in a disposable checkout. Keep its installer pin, synthetic provider and local
server. Omit the study's parent, exporter and Node preload injections. Enable
native capture on both the host and direct trace grant. Save each direct OTLP
JSON body under `data` in the collector JSON lines file, alongside the fixture's
`calls` and competing `otlp` logs. Run `python3 scripts/telemetry/codex/verify.py
<fixture-directory>`. Never publish the raw inputs.

The verifier walked from each observed model HTTP parent to the exact Bruk turn.
The mixed series had 448 unique direct spans, 22 verified primary or follow-up
requests, 12 titles, three incomplete paths and two disabled controls without
context. One cancellation lacked a completed request. Both requests in one
repository override case lacked a complete path. Four fresh override runs
subsequently verified four primary and four title paths on 112 unique spans.
All competing receiver files were empty. The direct queues reported zero drops.
Unrelated native roots and unverified records were rejected.

| Scenario | Trace fingerprint | Turn fingerprint | Main tokens |
| --- | --- | --- | ---: |
| Lead | 72ea6560cdb9 | f31bae9c8e8c | 360 |
| Helper | 72ea6560cdb9 | d18b07482e4e | 120 |
| Tool | 3241fcb56a7a | 5004fce9f32a | 240 |

Parallel chats had distinct traces. Reopen kept the ACP session under a fresh
trace. HTTP 503 followed by success finished idle. Exhausted retries, 401, 400
and failed SSE after 200 failed the Bruk turn. Command exit 7 allowed a follow-up.
The test server's response model did not establish a served model or billed cost.
These observations cover the stated local launch only. Enterprise enforcement,
cloud accounts, live billing and other builds remain unverified.

## Follow-up after the socket read fix

We repeated the mixed series with the receiver from `b56b05f`, which applies
the read deadline to accepted sockets on macOS. The same fixture and decoder
produced 471 unique direct spans. Of 39 HTTP attempts, 23 primary or follow-up
attempts and 13 titles reached their expected Bruk turn. Both repository
override paths were present. The cancelled main request was the only
unfinished path. Both disabled controls omitted trace context.

The model fixture saw the repository document in all four override and
disabled requests. The competing receiver stayed empty. No prompt, answer,
tool result, error, repository or header canary appeared in the direct
capture. The raw harness log did contain a synthetic error and must stay
private. All four direct queues reported zero drops and retries. The native
receiver counted 153 losses across the four groups, including rejected or
unmatched records. These counters measure different stages of delivery.

## Codex ACP 2.16.1 with Codex 0.178.0

On 19 December 2026 the BRUK-783 replay used Node 26.15.1 and a copy
of the managed package tree and installation state in a disposable profile.
The profile used a synthetic API-key marker and the loopback model fixture
for status checks and chats. Only the candidate version gate changed for the
native test. Bruk generated the parent, exporter and receiver as above.

The verifier found 439 unique direct spans in the mixed series, with 22
primary or follow-up paths and 12 title paths. Only the cancelled request
lacked a completed path. The lead, helper and command turns accounted for
360, 120 and 240 tokens. Reopen reused the session under a different trace.
Retry after 503 succeeded. Exhaustion, 401, 400 and a failed stream failed
the turn. Command exit 7 allowed a follow-up.

The host rejected project overrides of `CODEX_HOME` and `CODEX_CONFIG`
before launch. With those two variables removed, the repository override
and disabled controls produced 32 unique spans, one primary and one title
path, and two disabled requests without context. Both cases loaded the
repository document. The competing receiver stayed empty. Direct queues
reported zero drops and retries. The native receiver reported 153 losses
across the four groups, including rejected or unmatched records. This
exercise covers local parentage only.

With native tracing off and local rollout usage approved, a second replay
used the same managed build and a synthetic read-only MCP server. The
collector received three tool observations under one prompt. Both commands
had text and exit codes (0 and 2), and the MCP call had its text result.
Only the second command failed. Four response events explained the 480
tokens on the successful turn. A separate reopen kept the ACP session
and produced one response on each of two distinct traces.
