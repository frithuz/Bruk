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
