# Workflow event format

A workflow event records one occurrence such as a reviewer requesting changes.
Use a fixed name and put the changing details in fields. A document check can
use the same format without saving a file. The [JSON Schema](../../examples/workflow-events/schema.json)
covers declarations and logical records before OpenTelemetry encoding.
These examples describe the contract. Declaring an event grants no permission
to capture or send it.

## Name a category once

Choose a public `workflow_id` for the workflow and, in `steps`, map each local
invocation path to a public step ID. For example, the [document declaration](../../examples/workflow-events/document.json)
maps `quality/check` to `publishing.check`. Two installations using the same
approved ID report the same string. Rename a display label without changing the
ID. Give a different operation a new ID. Keep private labels local. Never use a
person, account, device or path as a shared ID.

The example has one event, `publishing.quality_checked`. Its `criterion` is
`readability` or `citations`, `passed` is a boolean and `issues` is an optional
count. See the [completed check](../../examples/workflow-events/occurrence.json).
A successful invocation can report that the document failed its quality check.

| Declaration | Rule in schema version 1 |
| --- | --- |
| Shared IDs | 1–64 ASCII characters. Each dot-separated part starts with a lowercase letter, followed by lowercase letters, digits or underscores. The host reserves 32-digit hexadecimal strings for opaque IDs. |
| Event name | A shared ID with at least two parts. Use your own namespace. Host namespaces including `run`, `bruk`, `workflow` and `otel` are reserved. No expressions. |
| Field name | One part, at most 32 characters. Host fields such as `trace_id`, `outcome`, `verified`, `provenance` and `destination` are reserved. |
| `category` | One of 1–32 distinct public IDs listed in `values`. Use this for reviewer roles, criteria and other comparisons. |
| `count` | Integer from 0 to 4,294,967,295. Count whole items, with the item defined by the field. |
| `boolean` | True or false. |
| `reference` | Opaque 32-digit hexadecimal token for a local key within one run and field. Reuse it across visits and event names. |
| `artifact_version` | The host-resolved UUID of an exact visible file version, when authorized. It grants no file access. |

A declaration set contains at most 64 events and 128 step mappings. A local
path has at most 256 UTF-8 bytes. Each event has up to 16 fields. A declaration
set and a record each fit in 64 KiB of compact UTF-8 JSON. Require all fields
unless marked `optional`. Omit absent fields. Missing means unknown, even for
counts and booleans. Reject unknown keys, unsupported types, nested payloads,
oversized values and undeclared categories. The host checks references against
the allowed source. A string resembling a UUID or token proves nothing.

## Attach an event to a completion or route

On the canvas, select the workflow or composite root. In **Details** choose
**Declare workflow events**. Enter a **Shared workflow ID**, add a named
event and define its fields. Choose `category` and enter a JSON list of IDs
such as `["editor", "proofreader"]` for a reviewer role. Select the state
that runs the operation and enter a **Shared step ID**. Display names can
change independently of these IDs.

Choose **Attach declared event** under **On completion** in **Details**, or
**On this transition** in **Transitions**. Enter a literal or a single
`{{ expression }}` for each field. Apply the edit to see a **Synthetic
preview** with sample values for dynamic fields and opaque references.
In [Bruk Help](../agents/bruk-help.md) pass the same YAML to
`validate_workflow` or `explain_workflow` to see `event_previews`.
Both checks use the editor’s validation. Neither runs a step nor contacts
a collector. A valid preview shows what an event could contain before
permissions narrow it.

The [document workflow](../../examples/workflow-events/document.yaml) has
no artifact declarations. Its root `meta.bruk.telemetry` contains the
declarations. The state that owns `check` attaches a completion by its
local invocation ID.

```yaml
meta:
  bruk:
    on_completion:
      check:
        publishing.quality_checked:
          criterion: citations
          passed: "{{ event.output.exit_code == 0 }}"
```

A completion sees a resolved invocation result, including a nonzero shell
exit or a gate answer, even when no guarded route matches. For an execution
failure, attach an event to the selected `onError` route instead. To record
only one alternative, put `meta.bruk.emit` on that transition object. In the
[review composite](../../examples/workflow-events/review.yaml), the approval
route reads the choice and the optional version offered to the reviewer.
The other route records the next revision number before increasing it.

```yaml
meta:
  bruk:
    emit:
      publishing.revision_requested:
        document: main
        revision: "{{ context.revision + 1 }}"
actions: [{type: bruk.increment, params: {field: revision}}]
target: write
```

Save the composite as `.agents/bruk/composites/review.yaml` and invoke it
with `src: composite/review`. Each machine declares its own events and uses
its own local paths. The parent can read only published outputs. A lane
cannot read a sibling’s results. Help marks an unavailable reference at
the binding, including on an optional field.

- Bindings run after guard selection and before the transition’s authored
  actions. A skipped alternative has no event. An initial target, a history
  target and a choice branch cannot carry events. Use an ordinary guarded
  transition when you need to record the branch.
- Use declared boolean and integer inputs, initialized top-level counters
  updated only by increment or reset, typed boolean and integer results,
  and a gate’s `choice`. Read `event.output` fields on completion or the
  invocation’s `onDone`. Read `steps.ID` fields only when the result is
  available on every route to this point. Notes, prompts, output text and
  arbitrary JSON stay private, including inside expressions.
- Give a `reference` a local key or nonnegative integer. The host scopes
  it to the run and field. An `artifact_version` requires a direct
  `{{ steps.ID.artifacts.NAME }}` or `{{ inputs.artifacts.NAME }}`
  selector and a host check of the visible version. No literal UUID,
  fallback or file contents are accepted.
- Omit optional fields with no binding or a missing or null value. A
  missing required value, failed calculation, unknown category or invalid
  version drops that observation with a diagnostic that omits the value.
  Disabling observations or losing one cannot change approval, routing,
  retries or the workflow result.

Save and reopen the chart or choose **Export full definition…** to keep the definitions
and attachments. The inspection export omits them. Each run freezes them
with the workflow and its composites, so a later edit affects future runs.

## Follow one decision across events

The [development declarations](../../examples/workflow-events/development.json)
give another team’s example vocabulary. The names and categories belong to
that workflow. Keep the same field name and local key to refer to the same
item. Local keys are 1–128 ASCII letters, digits, dots, underscores or hyphens.
The host makes them opaque before delivery.

| Occurrence under `delivery` | What the author means |
| --- | --- |
| `plan_written`, `plan_revised` | Write the first version with revision zero. Increment once per accepted revision to the same `plan`. A retried operation alone creates no revision. Group by the actual reported planning model when known. |
| `plan_retry` | Record a request to retry a planning attempt against the same `plan`. |
| `plan_approved` | Use the approved `version` reference, with `file` only if an authorized artifact exists. A later edit gets a new version. |
| `review_completed`, `finding_reported`, `finding_disposition` | Record every review, even one with zero findings. Reuse a finding key for repeated reports. Track verdict separately from whether someone fixed or dismissed it. Missing validation stays unknown. |
| `red_baseline`, `green_test_comparison` | Identify each eligible slice and baseline. During GREEN, check for edits to those tests. Count additions separately. Missing comparisons leave a gap. |
| `slice_transition`, `criterion_rework` | Reuse `work_unit` within the slice. Separate reopening from retries and new work. Give the reopening and each criterion link the same `rework` reference. Count that rework once overall. |
| `plan_comparison` | Compare against the exact approved version. Record an explicit assessment or `unassessed`. A new digest or a return to RED alone establishes no deviation. |

Try the [six worked queries](../../examples/workflow-events/queries/README.md)
on synthetic records or a Collector capture. The examples also compare operation
times across machines and show which answers remain available with Logs alone.

## Read a log record

The format follows the [OpenTelemetry Logs data model](https://opentelemetry.io/docs/specs/otel/logs/data-model/)
and [event conventions](https://opentelemetry.io/docs/specs/semconv/general/events/).
Use a named LogRecord for one committed step completion or selected transition.
A skipped route has no occurrence. Use [spans](../costs/opentelemetry.md#follow-a-run)
for operations and accounting. Keep occurrence IDs out of metric labels.

- `EventName` is the declared name or `run.metadata`. Default severity is
  INFO (9). Leave the body and severity text absent.
- `Timestamp` uses the time of the occurrence. Instrumentation supplies
  `ObservedTimestamp` when it observes the event. Both logical times
  (`occurred_ns` and `observed_ns`) count nanoseconds since the Unix epoch.
  The host supplies trace and span IDs together when available.
- Use `bruk.schema_version` (1), `bruk.run_id` and `bruk.event_id` on every
  record. Deduplicate by run and event ID. Redelivery preserves both IDs.
  A second visit gets a fresh event ID. These opaque 32-digit lowercase hex
  IDs remain usable without traces.
- The host supplies `bruk.kind` (`completion` or `transition`) and
  `bruk.provenance` (`workflow_assertion`, `agent_claim`, `operator_choice` or
  `host_observation`). Treat an assertion based on an agent report as a claim.
  Only the host can report its own observed execution result.
- Execution fields use `bruk.` followed by the key in the schema, except
  `failure` maps to `error.type`, `provider` to `gen_ai.provider.name` and
  `reported_model` to `gen_ai.response.model`. When permitted, correlate by
  `run_id` and `step_execution_id` (16 hex digits, fresh per attempt).
  Compare the same `step_id` across runs. `step_attempt` starts at 1.
  `workflow_version` is an opaque local revision. A composite path has at
  most 32 IDs. Lane and gate references are opaque.
- Read `duration_ns` as observed elapsed nanoseconds. Keep local and remote
  execution separate. Missing environment or duration stays unknown.
  The reported model, actual agent digest and later conditions belong to
  this observation. Count usage once on its accounting span.
- Read workflow fields as `bruk.workflow.<field>`. Each carries its scalar
  string, integer or boolean value. The type wrapper in the logical record
  distinguishes references and categories before encoding.

### Match a decision to its operation

A gate can stay open through a restart. Only its committed answer produces
an occurrence. A completion and its selected transition can each produce a
record with a different event ID and the same step execution ID. A parallel
join can have no single producing step. Restoring history emits nothing.
When **Continue** commits a previously unconfirmed result, an attached event
can appear then, with the original attempt ID and an unknown duration.

To attribute usage, start with distinct pairs of `run_id` and
`step_execution_id` for a work unit. Match those pairs to the accounting
spans, including any that arrive later. A step attached to several work units
has shared usage. Count each billable observation once across those units.
Logs alone tell you which route ran and which model the provider reported
when available. Missing accounting spans leave the cost unknown.

## Compare launch conditions

Use the single host-owned [run.metadata snapshot](../../examples/workflow-events/metadata.json)
from the initial freeze, before dispatch. Join by `bruk.run_id` across retries
and restarts. An edited chart, a new machine reading or a provider serving a
different model leaves this snapshot unchanged.

Use `bruk.metadata.` plus the field path, such as
`bruk.metadata.system.cpu_model`. Keep repeated entries together as lists of
key-value maps, with at most 64 entries per list. `partial` flags a shortened
snapshot, including omitted readings or field restrictions. An absent item
remains unknown even if the list fits. Never truncate a digest or replace an
unknown reading with zero. The example omits GPU details and thermal state.

| Group | Meaning |
| --- | --- |
| `workflow`, `composites` | Each approved ID goes with SHA-256 of the exact UTF-8 source and SHA-256 of compact execution JSON after note removal, preserving machine key order. Include transitive composites. |
| `frozen_execution_sha256` | SHA-256 of the compact JSON array containing compiler format, canonical workflow ID, workflow execution digest, sorted pairs of composite IDs and execution digests, and the sorted operation bindings map. |
| `agents`, `skills` | Approved or opaque IDs and SHA-256 of the resolved launch definitions. Hash compact JSON of each agent’s parsed definitions in root-to-leaf inheritance order, or the parsed skill object. Omit origin paths, rendered task data and live settings. |
| `models`, `settings`, `modules` | Configured step/provider/model combinations, concurrent step and subagent limits, timeout in seconds, worktree isolation and module IDs and versions. |
| Software | `bruk_version`, `bruk_build`, `runtime_version` and the record’s event schema version. |
| `repository` | Base commit (40 or 64 hex digits), dirty flag and optional SHA-256 of the full-index Git diff against that base, including untracked files, without color, external diff or text conversion. Omit an unknown revision. |
| `system` | OS name, version and build, architecture, hardware model, CPU or chip model, physical, logical, performance and efficiency core counts, GPU model and core count. Core counts fit in 16 bits. |
| `conditions` | Observation time in Unix nanoseconds, installed and available memory in bytes, memory pressure (`normal`, `warning`, `critical`), power (`ac`, `battery`, `ups`), low-power mode and thermal state (`nominal`, `fair`, `serious`, `critical`). |

Machine readings describe the host running Bruk. A provider call may run
elsewhere. On macOS, available memory estimates the bytes in free and
inactive pages. Linux uses `MemAvailable`. Later conditions are sampled at
operation completion, independently of the launch snapshot. A timed-out
machine or repository check leaves the affected readings unknown. Bruk
omits the dirty snapshot hash when the diff exceeds 4 MiB. For an isolated
worktree, the snapshot can identify the base commit before checkout. It
excludes uncommitted changes in the parent checkout. A pull request fetched
after launch starts with an unknown revision.

Digests use 64 lowercase hexadecimal digits. Machine, module, build, model
and provider tokens have a 96-character limit and restricted ASCII spelling.
Use only approved public values. Hardware and configuration combinations
can be sensitive. Never derive a machine identifier from them.

## Control access and compatibility

Delivery starts off. Apply capture limits and each recipient’s narrower
permission before queuing. Shared IDs, hashes, configuration, machine details
and references need explicit approval. A chart cannot select a destination.
Exclude private labels, raw definitions, paths, environment values, credentials,
user and host names, serial numbers, hardware UUIDs, commands, tool output,
prompts, replies and file contents. Keep the [signed audit stream](audit-delivery.md)
and [file publishing](publishing-artifacts.md) separate.

### Choose a recipient and review its fields

1. In **Settings › Telemetry › OpenTelemetry**, choose **Configure…**.
   Under **Workflow event capture**, turn on **Allow workflow events**.
   Use **Save** beside each edited text box to update the preview.
2. Paste the [document declaration](../../examples/workflow-events/document.json)
   into **Event names, fields and shared IDs**. Use a JSON list for multiple
   declarations with different event names. Remove fields or category values
   to withhold them. Keep only public IDs you want to share. Local keys in
   `steps` stay local. A blank declaration box allows no authored events.
3. For this example, enter `workflow_id, step_id, step_execution_id, outcome,
   duration_ns` under **Execution fields**. Under **run.metadata fields**
   enter `workflow.id, workflow.source_sha256, settings.step_timeout_seconds,
   system.cpu_model, conditions.available_bytes`. Use exact field paths from
   the [snapshot](#compare-launch-conditions), including for list entries
   such as `agents.sha256`. Leave this box blank to withhold the launch event.
   For later readings use the same `conditions.` paths in **Execution fields**.
   A reading includes its observation time.
4. Under **OTLP/HTTP workflow events**, set the full recipient address ending
   in `/v1/logs`. Use `http://127.0.0.1:4318/v1/logs` for a local Collector
   or HTTPS for a remote one. If it requires authorization, enter the complete
   value under **OTLP credentials in Keychain** and choose **Apply** with
   event approval off. Saving a new header or removing one requires a fresh
   approval. Changing the address clears the previous header. For a module
   that supports Logs, use the section named for that module.
   Repeat the choices for that recipient. For example, omit
   `system.cpu_model` and `conditions.available_bytes` here to withhold
   machine readings. Review **Workflow event preview** for the exact
   destination, event names, shared IDs, categories and fields allowed in
   both places. Trace and span IDs need separate approval in both places.
5. Choose **Approve these workflow events**, enable **Allow external
   delivery** and choose **Apply**. Changed access or a new recipient clears
   approval. Review the new preview before approving again. Clear approval
   and apply to revoke the permission. A new grant applies to new runs.
   Changing folders cancels pending deliveries from the previous folder.

### Check workflow delivery

Use **Test logs with an empty batch** to check a direct endpoint and its
Authorization header. This sends an explicit test even when delivery is off.
To verify the fields, run the [document workflow](../../examples/workflow-events/document.yaml)
and check for `publishing.quality_checked` in the collector. Choose **Refresh**
to reload **Workflow event delivery** for each recipient. This also discards
unsaved changes.

Look for service `Bruk`, scope `dev.bruk` version `1` and `eventName`. OTLP
JSON has `logRecords` under `resourceLogs[].scopeLogs[]`. The occurrence
and observation times are `timeUnixNano` and `observedTimeUnixNano`. Read
integers from decimal strings in `intValue` and keep them as integers.
Read booleans from `boolValue` and IDs and digests from `stringValue`.
Repeated definitions use `arrayValue` of `kvlistValue` entries.
`run.metadata` carries `bruk.provenance = host_observation`. Machine
details and digests stay out of metric labels.

- **Dropped** counts local losses such as a full queue or exhausted retries
  after a temporary refusal. **Rejected** counts known refusals. A partial
  response gives a count without identifying the rejected records. Check
  access for HTTP 401 or 403 and the schema for HTTP 400.
- **Uncertain** counts records left without a trustworthy acknowledgement.
  A lost reply can hide a successful write. Deduplicate by `bruk.run_id` and
  `bruk.event_id` even after success. An acknowledgement covers that hop
  alone. The recipient controls storage, retention and queries.
- Each recipient can queue 256 records in memory. Bruk groups up to 64 records
  or 256 KiB over 100 ms. HTTP attempts have a four-second limit.
  Following the [OTLP response rules](https://opentelemetry.io/docs/specs/otlp/#otlphttp-response),
  Bruk retries connection failures, lost replies and HTTP 408, 429, 502,
  503 or 504 up to three times with randomized exponential backoff. A
  `Retry-After` longer than ten seconds drops the batch and throttles that
  destination. Bruk never retries partial acceptance.
- A stalled or offline receiver can leave gaps. Workflows continue. Quit
  allows up to 300 ms across destinations. Restart restores saved permissions
  and clears queues and counters. Bruk does not replay missed events from
  local files or the [signed audit queue](audit-delivery.md). A held run
  can resume delivery only under its original permission.

### Reading another version

Readers should skip unsupported versions and ignore unfamiliar optional
attributes on received Logs. Keep each name tied to one compatible field
structure. Choose a new event name for an incompatible meaning, unit or
required field. Changes to host semantics or wire types require a new schema
version. Writers validate against the frozen declaration before permissions
narrow the record. A missing event or withheld field leaves a gap in coverage.
