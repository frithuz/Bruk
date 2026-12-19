# OpenTelemetry

Use a trace to see where one run or chat turn spent time. Use metrics to
compare many operations. Use [workflow Logs](../workflows/events.md)
for individual decisions and launch conditions. Bruk can send each signal
independently to an OpenTelemetry Collector. All external delivery starts off. No exporter
module or vendor account is required. The [Dashboard](README.md)
works with delivery off.

## Connect a collector

1. Open **Settings › Telemetry › OpenTelemetry** and choose **Configure…**.
   Under capture, choose workflows, chats and tool activity. Start with
   metadata only. Keep native spans and transcript access off for a first test.
2. Under **OTLP/HTTP traces**, enter the full trace endpoint, for example
   `http://127.0.0.1:4318/v1/traces`. Select **Send traces** and the sources
   this collector may receive. For metrics, independently configure
   **OTLP/HTTP metrics** at `http://127.0.0.1:4318/v1/metrics` and select
   **Send metrics**. Use HTTPS beyond numeric loopback. Bruk sends OTLP
   JSON over HTTP. A gRPC listener needs a separate HTTP input.
3. Optionally set an environment such as `development` for traces or metrics.
   In **OTLP credentials in Keychain**, enter the complete Authorization
   value for each endpoint that requires one. Leave it blank to keep a
   saved header at the same address. To rotate it, enter a replacement.
   Changing the endpoint clears its previous credential.
4. **Test traces with an empty batch** or **Test metrics with an empty batch**
   sends an explicit test with the corresponding header, even before you
   enable delivery. A successful response checks reachability and acceptance
   of the empty request. Verify a real record separately.
5. Turn on **Allow external delivery** and choose **Apply**. Run a short
   workflow or send a test chat. Choose **Refresh** to reload saved settings
   and delivery health. Refresh discards unapplied edits.

For Logs alone, [choose the workflow fields and recipient](../workflows/events.md#choose-a-recipient-and-review-its-fields)
at `http://127.0.0.1:4318/v1/logs` or your HTTPS address. Both trace
and metric switches can stay off. The collector needs a Logs pipeline.

To use only a module, leave the direct delivery switches off. Choose the exporter
under **Settings › Telemetry** to set up its connection. For a local module,
[install and approve it](../modules/managing.md) first. Return to **Telemetry**
and choose **Configure…** or **Refresh** under **OpenTelemetry** to review its
destination and approve signals. The [local relay](../modules/exporters.md)
is a working example. [Langfuse](langfuse.md) accepts traces and offers viewer links.
A module and a direct collector can also run together
at different endpoints. Each has a separate queue and access choices.

## Control what leaves the Mac

Bruk applies your capture choices and each recipient's narrower permissions.
Approve a source in both places. Default metadata includes opaque IDs, times,
outcomes, usage and some model labels. Private labels can appear as opaque
values. Prompt text, reply text, tool inputs and tool outputs have separate
switches. They can contain confidential information. Redaction and size
limits can omit or shorten text, and cannot identify every sensitive value.
Use synthetic content to check exactly what a recipient sees.

[Workflow events](../workflows/events.md#control-access-and-compatibility)
have their own capture and recipient settings. **Workflow traces and metrics**
doesn’t enable them. When a workflow declares an agent reply as a file, Bruk
excludes that reply from telemetry from the first chunk. Even with **Reply
text** on, a failed, retried or unsaved artifact reply stays private. The
recipient can still receive approved timing, outcomes and usage.

Clear a destination's signal approvals and apply to stop that route.
**Stop all** cancels Bruk's trace, metric and workflow event deliveries and
keeps your choices.
[Audit Logs](../workflows/audit-delivery.md) use separate project or
organization settings. In-flight
requests might already have reached a receiver. Remove saved headers
separately if you want to delete them from Keychain. Ask the recipient
to delete previously delivered data under its retention policy. Opening
old work doesn't send it again.

Organization-managed and independently configured provider exporters have
their own permissions, credentials and retention. Bruk cannot redact, stop
or recall that traffic. Combined enterprise traces under forced or disabled policy remain unverified for both Claude and Codex.
A collector administrator would need to demonstrate matching sampled
parents in the same tenant. Local tests establish no enterprise support.

## Follow a run

In your collector, filter for `service.name = Bruk` and open a
`workflow.run` trace. Expand `workflow.lane` and `workflow.step`. When
attempt 1 fails and attempt 2 succeeds, the two steps have distinct span
IDs and the same logical step ID. Compare `bruk.attempt` and
`bruk.outcome`. The final run can succeed after a failed step.
Follow `agent.child` to the delegated `agent.turn` and its tools.
A wait on that child is separate from the child's work. Parallel spans
overlap, so adding their durations overstates elapsed time.

A held run can have visible children before its final root arrives.
On resume, look for `workflow.resume` on the same trace. A chat gets
a separate `chat.turn` trace for each turn. Group by `session.id` to
find the next turn after reopening a conversation. A destination with
viewer links can offer an action once it acknowledges the selected work.

### Filters for a collector

These names apply to Bruk's direct OTLP output. Use your receiver's trace
search for individual runs. For aggregate comparisons use the matching
delta metrics over the same time range.

| Question | Filter and calculation |
| --- | --- |
| Which runs succeeded? | Count `workflow.run` spans with `bruk.outcome = success` divided by all finished `workflow.run` spans. Exclude still-open runs. |
| How long did approvals take? | Select `wait.approval` and `wait.permission`. Compare duration with `wait.queue`, `wait.child` and `wait.machine` separately. |
| Which models are slow? | Compare `model.request` duration by `gen_ai.provider.name` and `gen_ai.request.model`. Keep `model.title` separate. Use `agent.turn` for turn-only providers. |
| Which commands failed? | Select `agent.tool` with `bruk.outcome = failure` or a nonzero `bruk.exit_code`. Inspect the enclosing turn and the next attempt. |
| What did successful runs use? | Select traces with successful `workflow.run` roots. Sum the five token categories and available `bruk.cost.usd` on the accounting spans below, then divide by the number of successful roots. Report missing prices and estimates separately. |

For a quick local check, save one complete OTLP trace request body per
line in `traces.jsonl`. This prints trace ID, span ID, parent and operation
for the turns and model requests. It does not print captured content.

```sh
jq -r '.resourceSpans[].scopeSpans[].spans[]
  | select(.name == "agent.turn" or .name == "model.request" or .name == "model.title")
  | [.traceId, .spanId, (.parentSpanId // "-"), .name] | @tsv' traces.jsonl
```

## Read usage once

For managed agents, count the main report on `agent.turn` and separately
reported late deltas on `agent.usage`. For direct OpenRouter steps count
`model.request` with `bruk.source = module`. Ignore inclusive step totals,
native request counters, rollout events and transcript events in that sum. The token fields
under `bruk.usage` are `input_tokens`, `cache_read_tokens`, `cache_write_tokens`,
`output_tokens` and `reasoning_tokens`. A missing cost stays unknown.
`bruk.usage.cost_is_estimate` distinguishes a provider estimate. A price a
viewer infers from its own rate table is separate from Bruk's figures.

For example, one prompt can trigger a model call, a tool and another call.
A provisional 120 followed by a final 240 counts as 240. A lead using 360
and its helper using 120 account for 480 together. A different Antigravity
turn reported 352, explained by responses of 120 and 232. When the second
response failed, only the known 120 were retained as incomplete.

## Provider coverage

The following local cases were exercised on Apple silicon macOS with
synthetic model endpoints. Actual account policies, model availability
and live billing were outside those checks. **Verified native spans**
requires both approvals and a supported isolated launch. An unknown build
or unsafe boundary keeps the Bruk turn. After upgrading, recheck the build,
policy, ancestry, retries and usage before relying on native detail.

| Provider and tested build | What to expect |
| --- | --- |
| Claude Agent ACP 0.117.1, SDK 0.3.341, Claude Code 2.1.341 | One parent per SDK query. Interactions, requests, tools, permissions and titles can nest beneath it. A refusal and re-prompt can share that parent. A new turn needs a new query for fresh ancestry. Late titles may affect a later cumulative cost report. Subscription figures are estimates. |
| Codex ACP 2.14.1 with Codex 0.177.4, or Codex ACP 2.16.1 with Codex 0.178.0 | One parent per app-server process. Look for HTTP attempts in events, including a retry inside a single request. A title can run on a separate thread of conversation. The requested model does not prove the served model. Cost is unknown. |
| Antigravity CLI 1.5.30 | Bruk spans and Agent Client Protocol (ACP) events. No native tracing. A normal ACP stop can leave an uncertain outcome when warnings and provider failures look alike. Request time, background work, served model and price may be unavailable. |
| OpenRouter Model call | The module supplies request and attempt information, actual reported usage and cost when available. |

Local Claude and Codex capture is limited to eligible API-key modes or
isolated disposable profiles without a login marker. A live session reused
for another turn can continue with Bruk-only coverage. The receiver
requires the actual trace ID and parent chain. No separate correlation
mode or hook-based capture has been verified for release. Read-only
sessions retain the same workspace and tool restrictions.

**Codex response usage from local rollouts** starts off. To use it, enable
it at capture and for the trace recipient. When native tracing is unavailable
on Codex ACP 2.16.1 with Codex 0.178.0, Bruk can check the selected account's
local session history. It matches the final message to a completed turn and
checks each token category against the ACP totals. Only numeric response
detail leaves that file. Bruk skips ambiguous, partial or oversized histories.

Look for `agent.usage` under `agent.prompt` with `bruk.source = codex_rollout`.
An incomplete observation means Bruk couldn't verify a breakdown. Event
times show when Bruk recorded the counts. They don't measure request latency
or establish which model served the request or what it cost.

**Antigravity response usage from local transcripts** is a separate
permission at capture and at the trace recipient. It lets Bruk read the
matching private transcript for numeric response detail. It starts off.
Missing, changed, ambiguous or oversized files can leave no breakdown.
It never authorizes raw transcript export. Turn it off to stop future
reads and delivery.

## Missing records

The following applies to traces and metrics. For workflow Logs, see
[Check workflow delivery](../workflows/events.md#check-workflow-delivery).
For the durable audit queue, see [Check delivery](../workflows/audit-delivery.md#check-delivery).

- Check the current Bruk folder, global switch, signal, endpoint suffix and
  both sets of source permissions. Refresh after saving module settings.
- For access errors, check the correct signal's header and project. Test
  the endpoint again. Redirects are refused.
- A slow receiver can lose records. Each destination holds at most 256
  queued records in memory. Bruk groups records for up to 100 ms and tries
  transient failures up to three more times. A restart clears unsent work.
  Metric sums and histograms are deltas for each batch, with no persistent
  cumulative counter or idle samples.
- Children may arrive before their parent. A cutoff, cancellation, dropped
  batch or narrower grant can leave gaps. Native collection drains for up
  to three seconds after a turn, subject to permission and session reuse.
  Quit allows a short bounded flush. Bruk never invents a missing parent.
