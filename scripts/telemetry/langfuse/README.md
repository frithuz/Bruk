# Langfuse ingestion replay

On 14 December 2026 the replay ran against disposable Langfuse OSS 4.98.0
(events only), ClickHouse 26.3.62.3 and Chromium 160 on Apple silicon.
The seven synthetic traces use the sanitized structures and counts from
BRUK-550, BRUK-551 and BRUK-552. All times are illustrative. This exercises
the receiver independently of Bruk, provider installations and real billing.

## Repeat the check

From the repository root, run `pnpm telemetry` for the offline checks.
The [Rust fixtures](../../../crates/factory-module-langfuse/tests/support)
build independent synthetic observations and exercise the shipped exporter
with in-memory settings and HTTP responses. The tests compare accounting,
parent links and prices, including duplicate requests, late delivery and
partial rejections. No provider, Langfuse project or credential is needed.

Run `pnpm --filter @bruk/langfuse run print` to
preview all four payload sets. For plain OTLP/HTTP JSON, one request body
per line, select an example mode.

```sh
pnpm --silent --filter @bruk/langfuse run print replay
pnpm --silent --filter @bruk/langfuse run print module
pnpm --silent --filter @bruk/langfuse run print chat
pnpm --silent --filter @bruk/langfuse run print managed
```

The same executable runs directly with
`cargo run --quiet --locked --offline -p factory-module-langfuse --example langfuse -- replay`.
Use `all` for all four sets in the order above.

| Mode | Offline output |
| --- | --- |
| `replay` | 12 independent batches with 40 observations, including one repeated ID |
| `module` | 31 observations from the metadata-only exporter fixture |
| `chat` | Six observations for two synthetic questions and answers |
| `managed` | 42 observations preserving the [recorded ancestry](managed.json) |

### Optional local project

The offline pipeline includes the client tests. Run `pnpm --filter @bruk/bundle run test:telemetry`
to select them alone.
The synthetic server tests wrong project scope, redirects, delayed indexing,
partial rejection, changed observations and missing results.

For an actual ingestion check, bind a disposable Langfuse v4 instance to
`127.0.0.1` and start an empty project with ID `bruk554`. Create a temporary
key scoped to that project alone. To test automatic pricing, give the
project a token model named `bruk-synthetic` with pattern `^bruk-synthetic$`,
$0.0001 per input token and $0.0002 per output token.

Choose one command from the repository root and substitute the local web port.

```sh
pnpm -C crates/factory-bundle telemetry:live replay --port 34554
pnpm -C crates/factory-bundle telemetry:live module --port 34554
pnpm -C crates/factory-bundle telemetry:live chat --port 34554
pnpm -C crates/factory-bundle telemetry:live managed --port 34554
pnpm -C crates/factory-bundle telemetry:live routes --port 34554 --build
```

Enter the disposable secret at the hidden prompt. For automation, add
`--secret-stdin` and supply one line on standard input from a private source.
Keep the secret out of command arguments, environment variables and logs.
The client ignores proxy and credential settings, rejects redirects, and
checks project access before submitting traces. It polls the latest 100
observations, compares them with the submitted spans and prints totals and
local viewer links. The client timeout defaults to 120 seconds. Use
`--timeout SECONDS` to select a limit from 1 to 300 seconds. The packaged
check in `routes` runs separately before this timeout starts.

Revoke the temporary key, discard the project and stop the instance after
the check. Start fresh before repeating a managed replay, including
`routes`, since the recorded graphs use fixed IDs.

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

Run `pnpm -C crates/factory-bundle telemetry:live module --port 34554` from the repository root for the
same disposable project as above. The test sends children before roots and
checks IDs, parents, levels, observation types, total tokens and prices
through the observations API. The fixture uses synthetic clock offsets,
models and IDs. No agent or model request runs.

Run `pnpm -C crates/factory-bundle telemetry:live chat --port 34554` to check two synthetic
Claude turns with prompt and reply text enabled. The replay sends the
attempts and agent turns first, then the completed roots. It checks the
stored input and output, session and trace IDs, token totals and estimate
metadata. To print this payload offline, use `pnpm --silent --filter @bruk/langfuse run print chat`
from the repository root.

On 16 December 2026 the Langfuse 4.98.0 viewer showed each question and
answer on the `chat.turn` Preview tab. The session grouped two distinct
trace IDs. The observations API confirmed that only the two `agent.turn`
observations counted toward the 89,868 tokens (57,168 and 32,700).
Both estimates appeared in metadata and reported cost stayed empty.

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

## Combined delivery check

Run `pnpm -C crates/factory-bundle telemetry:routes --build` from the repository root on macOS to
package Bruk Dev and check the three destinations together. To reuse a
current Dev bundle, omit `--build`.
The check runs a verified private copy with an isolated profile, the shipped
Settings and Langfuse exporter, direct OTLP queues and a separately built
SDK relay. All traffic stays on loopback. No Langfuse server or credential
is needed. The result lists span counts and the common token total.

For optional ingestion, use a **fresh** local project as in
[Optional local project](#optional-local-project). From the repository root run
`pnpm -C crates/factory-bundle telemetry:live routes --port 34554` on macOS. Add `--build` to rebuild
the Dev app. The packaged check uses
only synthetic credentials. It verifies each route's headers and the
project switch before the client prompts for the disposable credential.
The client checks project access, submits only accepted original-project
traces, and separately replays the managed graphs. It prints five local URLs
for signed-in inspection. Discard the project afterwards. The recorded
graphs use fixed IDs.

### What the check covers

- The Dev app runs a local shell workflow with a failure, retry, two
  parallel lanes and an approval. A scripted agent handles two chat turns.
- A second workflow uses the host's span API to suspend a root, wait for
  delivery and restore its identity. It supplies synthetic Antigravity,
  delegated Codex and OpenRouter reports. This isolates delivery from the
  separate [provider checks](../usage.md) and the runner's restart tests.
- The bridge rejects a later machine wait with HTTP 429 and a five-second
  retry delay. During the delay, the app revokes the grant, disables the
  module and checks that the link is gone. It re-enables the module with
  a second project, approves twice, then disables it again. The new project
  receives one recovery span. The original admits no further deliveries.
  The other routes keep the original trace and receive the resume, final
  root and subsequent cleanup.
- The [recorded graphs](managed.json) retain only the synthetic trace ID
  and rows of span ID, parent ID, operation, source and outcome. The Claude
  rows follow the tool case from the [Claude launch](../claude/README.md).
  The Codex rows are the model, title and tool paths from the
  [Codex launch](../codex/README.md). The production encoder replays each
  graph with its turn counters, illustrative durations and delayed titles.
  The client follows all six request and title paths back to the original
  turn in Langfuse. These are separate replays of managed ancestry. No
  live model accounts, subscription prices or enterprise deployments
  were tested.

### Sanitized viewer evidence

Langfuse OSS 4.98.0, Chromium 160, macOS 27.3 on Apple silicon,
14 December 2026. The signed-in trace trees and observations API agreed
on these results. Durations vary across runs. The checks compare each
observation's start and end with the submitted time at millisecond
precision, including delayed parents.

```text
workflow.run                                 Success
  workflow.execute
    workflow.step                            Error
      workflow.shell                         Error (exit 7)
    wait.machine
    workflow.step                            Success (attempt 2)
    workflow.lane
      workflow.step
        workflow.gate
          wait.approval
    workflow.lane

workflow.run                                 592 tokens
  workflow.execute                           Held
  workflow.step                              Error
  workflow.resume
  workflow.step
    agent.turn                               352 tokens
      agent.child
        agent.turn                           120 tokens
          agent.tool
    model.request                            120 tokens, $0.012345
      http.attempt                           Warning
      http.attempt                           Success

conversation                                 240 tokens
  chat.turn                                  120 tokens
  chat.turn                                  120 tokens
```

The separate managed replays preserved all 42 IDs and parent references.
Claude Agent ACP 0.117.1 with Claude Code 2.1.341 showed 240 tokens and
$0.002088 in the projected tool case. Codex ACP 2.14.1 with Codex 0.177.4
showed 240 tokens with unknown cost. Each turn had two model requests
and one late title. Neither title changed the total.

For the [manual examples](../../../man/costs/langfuse.md), the observations
API returned two failed steps and one failed shell at `ERROR`, one
`wait.approval`, four `TOOL` observations, one `gpt-5.5` generation,
one `outcome=retry` attempt and four `usage_kind=turn_summary` rows.
The resumed workflow supplied the only reported price in that series.
The chat estimate stayed in metadata.

The ad hoc signed Bruk Dev package passed the Dev channel check and
the combined run in a fresh profile. The app sent **45 spans** each
to direct OTLP and the relay with identical trace IDs, span IDs and
parents. The original Langfuse project accepted **40 observations**,
including the preflight before revocation. The five additional spans on the
independent receivers were the refused wait, resume, final root, new
project's recovery and post-disable cleanup. All three receivers agreed on **832 tokens**
for the delivered usage. The test used in-memory credentials. Cloud
regions, physical Keychain storage and live billing were outside the
packaged check. To check the embedded manual's catalog and links
separately, run `pnpm exec cargo nextest run --locked -p factory-manual --lib`.
