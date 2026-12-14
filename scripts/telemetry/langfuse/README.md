# Langfuse ingestion replay

On 14 December 2026 the replay ran against disposable Langfuse OSS 4.98.0
(events only), ClickHouse 26.3.62.3 and Chromium 160 on Apple silicon.
The seven synthetic traces use the sanitized structures and counts from
BRUK-550, BRUK-551 and BRUK-552. All times are illustrative. This exercises
the receiver independently of Bruk, provider installations and real billing.

## Repeat the check

Run `python3 replay.py` to print the OTLP/HTTP JSON requests, one per line.
For live verification, start an empty loopback-only Langfuse project with
ID `bruk554`. To test automatic pricing, give the project a token model named
`bruk-synthetic` with pattern `^bruk-synthetic$`, $0.0001 per input token
and $0.0002 per output token. Run `python3 replay.py --port 34554` with
your local web port and enter the disposable secret. The script checks the
project, posts delayed batches, prints viewer links and compares the latest
100 observations with the submitted spans. Discard the project afterwards.

## Results

The two viewer routes worked in a signed-in browser. The trace route was
`/project/bruk554/traces/{traceId}` and the conversation route was
`/project/bruk554/sessions/{sessionId}`. These IDs came from Bruk's spans.
A session grouped four traces. The legacy public trace read endpoint returned
404 on this setup. The v2 observations endpoint preserved all 39 distinct
IDs, parent edges, levels, observation types, session IDs and filter metadata.

The trace tree showed the following structure, condensed from the viewer.

```text
run  1.60s  240 tokens
  parallel.checks
  parallel.review
    step.attempt.1  Error
    step.attempt.2
      turn
        claude_code.interaction
          title
          claude_code.llm_request  120 tokens
          claude_code.tool
            approval
            execution
          claude_code.llm_request  120 tokens
  hold  0.40s
  resume
```

The requests arrived before their ancestors and the title arrived after
the final root. Sending the first request twice yielded **40 rows** via
`GET /api/public/v2/observations`. The trace tree counted it once.
Deduplicate by trace and span ID before summing. On uncertain acceptance,
avoid replaying a completed observation to this destination. End the root
once after recovery. The separate-root control held its related trace ID
in metadata and had no parent, so it stayed a separate trace.

| Case | Viewer and API observations |
| --- | --- |
| Claude | Two foreground generations summed to 240. The title's separate 120, ACP rollup and estimated cost remained metadata. |
| Codex | Three lead generations and one under the helper summed to 480. The stream spans contributed no extra tokens. The failed stream and its agent both showed Error. |
| Antigravity | The turn contained two events and a tool. Response metadata summed to 120 + 232 = 352. The incomplete turn retained 120. Neither appeared as a measured generation or added to the session's 480 native generation tokens. |
| Pricing control | With 100 input and 20 output tokens the matching model inferred $0.014. An explicit total of $0.012345 overrode inference. Moving the model to metadata left cost null. A model filter matched the first two observations only. |

Use `langfuse.observation.type` and `langfuse.observation.level` to preserve
the distinction between chains, agents, tools, events and generations.
Copy approved trace name, session ID and `langfuse.trace.metadata.*` fields
to every relevant descendant. Filter observations on workflow and provider
metadata, then select ERROR to locate failures. Inspect duration on the
root for end-to-end latency. Sum generation usage once per unique foreground
request, including cached tokens only once. Use JSON strings for
`langfuse.observation.usage_details` and `langfuse.observation.cost_details`.
For unknown or estimated prices keep the model in observation metadata
and omit all model attributes that could trigger inference. Use the metadata
filter for these models. Send authoritative ACP totals, retries, wait and
latency distributions to a metrics destination.

## Connection contract

The tested read-only connection check used `GET /api/public/projects` and
matched the project ID. This proves key scope only. The ingestion check
used `POST /api/public/otel/v1/traces`, `Content-Type: application/json`,
`Authorization: Bearer <secret>`, `langfuse-project-id: bruk554` and
`x-langfuse-ingestion-version: 4`. Check status and partial rejection,
then verify the records separately because processing is asynchronous.

[Langfuse's region and protocol guide](https://langfuse.com/integrations/native/opentelemetry)
also lists HTTPS hosts `cloud.langfuse.com` (EU), `us.cloud.langfuse.com`,
`jp.cloud.langfuse.com` and `hipaa.cloud.langfuse.com`. Those deployments,
reverse proxy subpaths and other versions remain untested. Use the selected
deployment's base URL and matching project ID for both ingestion and links.
See the [v4 mapping](https://langfuse.com/integrations/native/opentelemetry/migration-to-v4)
and [signal limits](https://langfuse.com/faq/all/opentelemetry-logs-metrics-span-links).
The optional module needs only traces. Its display and pricing rules belong
in the module, independent of host accounting and other destinations.

## Production mapping

Run `python3 verify_module.py` to compile the exporter and print the
serialized metadata-only fixture. Add `--port 34554` for the same
disposable project as above. The test sends children before roots and
checks IDs, parents, levels, observation types, total tokens and prices
through the observations API. The fixture uses synthetic clock offsets,
models and IDs. No agent or model request runs.

On 14 December 2026 Langfuse 4.98.0 accepted all 31 distinct observations.
The signed-in viewer and the API agreed on the following results.

| Trace | Viewer |
| --- | --- |
| Claude | One second, 240 tokens. The first step showed Error under a successful run. Its retry included a title, two foreground requests and one tool after duplicate suppression. |
| Codex | 480 tokens. The lead accounted for 360 and the child for 120. Both HTTP attempts appeared and the retry showed Warning. |
| Antigravity | 352 tokens on the turn. Two response events contributed no extra usage. Its session with the Codex turn showed 832 tokens. |
| OpenRouter | The direct request showed 120 tokens and $0.012345. The unresolved request with a missing parent showed Warning and contributed no reported cost. |

The production policy uses the accounting owner described in
[Reconciling usage](../usage.md). A native request can arrive late or
never reach the collector. For managed agents, `agent.turn` carries
`usage_kind=turn_summary` and contributes once, even if the viewer also
shows individual generations. Native request details, transcript events
and background titles are informational. A direct module request owns
its own generation report. The first replay's pricing control remains
a separate experiment.

The second replay tested the filters `level=ERROR` (one workflow step),
`metadata.outcome=retry` (one HTTP attempt) and `model=bruk-synthetic`
(one direct generation). Use observation metadata for reported and
requested model names where the price is estimated or unknown. The
receiver derives latency from the root's start and end timestamps.
Use `step_execution_id`, `step_attempt` and `workflow_version` to compare
executions, including a handled failure under a successful root.

## Desktop links

Run `pnpm test:self-host --build --trace-links` on macOS. The packaged Dev
app runs a local workflow and opens a saved chat in a temporary profile.
The fixture uses the shipped module's settings and link handler, supplies
a local delivery acknowledgement and intercepts URL opens in Native Shell.
It checks the selected trace and session under the self-hosted base path
`https://viewer.invalid/team/project/offline/`, then disables the module
and checks that its action disappears. No browser, network or key is needed.

A profile retains up to 4,096 recent trace and session references per
destination grant. The index contains opaque IDs. An unavailable link
may mean delivery is pending, the reference expired, or the project or
grant changed. Viewing an old record never starts a new trace. A receiver
can acknowledge a batch before the trace is visible in its web app.

On 14 December 2026 an ad hoc signed Bruk Dev bundle built with Native
Shell 0.9.0 on macOS 27.3 (arm64) passed the channel and signature check.
The self-host launcher reported both `trace_links: passed` and
`module_checks: passed` in the same isolated run. Separate host tests
checked concurrent workflows, a hold and resume, profile isolation,
reloading receipts, rejected deliveries and multiple link providers.
