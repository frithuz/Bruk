# Write an OpenTelemetry exporter

An exporter is a module contribution that consumes approved records from
Bruk. The user can choose your service, [direct OTLP](../costs/opentelemetry.md),
or both. Each receives its own copy. Keep the service's field names, access
keys and pricing logic in your module.

## Run the local example

The [relay](../../examples/native-module/examples/relay.rs) uses the Rust SDK
in a standalone Cargo workspace. It maps records to a small JSON payload
and asks Bruk to send it to a loopback service. It needs no account.
Start in a Bruk checkout with the workspace dependencies
installed. Use a fresh output folder.

```sh
out="$(mktemp -d)"
pnpm module:package --example relay "$out"
pnpm module:check "$out/acme.relay" --scenario examples/native-module/relay/scenario.json
pnpm module:receive relay
```

The [scenario](../../examples/native-module/relay/scenario.json) runs offline
and checks exact replies for a destination, a mixed batch, flush and shutdown.
The last command starts the test receiver at `http://127.0.0.1:4319/records`.
Keep it running. Use synthetic data, since each accepted batch appears in
your terminal.

1. Open a fresh [Bruk Dev session](../about/bruk-dev.md). In **Settings ›
   Modules**, choose **Install Module…** and select the printed ZIP. Review
   and approve **Local telemetry relay**. As with any local executable,
   install only code you trust.
2. In **Settings › Telemetry › Local telemetry relay**, confirm the port.
   If necessary, change it and restart the receiver with the matching
   `--port` argument, for example `pnpm module:receive relay --port 4321`.
3. In **Settings › Telemetry › OpenTelemetry**, choose **Configure…**, allow
   external delivery and approve traces and metrics under the relay. Keep
   both direct send switches off. Choose **Apply**.
4. Run a test workflow and send a chat. Each printed trace row contains
   `trace`, `span`, `parent`, `operation` and `outcome`. Metric rows carry
   `measure`, `unit`, `amount`, `kind` and `operation`. Look for the chat
   parent and a child agent turn with the same trace. Sum only
   `bruk.usage.tokens` rows for token totals.
5. Optionally send direct OTLP to a different receiver. Restrict the relay
   to workflows and compare the next run's IDs. The next chat should appear
   only at the direct collector. Disable the relay and check direct delivery
   again. Uninstall to remove the package and its grant. Stop the receiver
   with Control-C.

## Declare the contribution

For traces and metrics, use module API 0.7, [protocol 1.0](protocol.md) and the version 1
[exporter contract](../../crates/factory-module-api/src/exporter.rs).
See the [complete package declaration](../../examples/native-module/relay/module.json).
Include `telemetry.export.v1` in both feature lists for a dedicated
exporter. Require the same feature at startup with `run_with_features`.
A host without the required feature refuses the package. Existing modules
can omit the contribution.

Declare `contributions.exporter` with `version` set to 1, at least one of
`traces` and `metrics` enabled, and `links` enabled only with traces.
Return an identical registration at initialization. In Rust, implement
`Module::exporter` and return your `Exporter` handler. Request only the
network hosts your service uses. Request settings access for configuration.
Use [host services](host-services.md) and [secret pickers](settings-panes.md#picking-one-of-bruks-secrets) for
a service that requires credentials.

Return a stable, public project identity and full endpoint from
`telemetry.destination`. Return null until configured. Keep credentials
out of both values. Bruk checks the declared network access, shows the
destination for review and requires separate signal and capture grants.
A new endpoint or project needs a new approval. Review changes to grants
in **Settings › Telemetry**. Enabling a module alone grants no telemetry.

## Accept workflow Logs

Use API 0.8 and protocol 1.0. Put `telemetry.export.v2` in both
`features` and `required_features`, and pass `exporter::LOGS_FEATURE` in
both lists to `run_with_features`. Declare and register the same
`contributions.exporter`. A Logs-only declaration looks like this.

```json
{"version":2,"logs":true,"traces":false,"metrics":false,"links":false}
```

In Rust use `exporter::Contribution::logs()`. You can also set `traces`
or `metrics` to true and handle those separately through the unchanged
version 1 batch method. The host checks each grant independently. Version
1 declarations keep their existing feature and receive no Logs.

Implement `Exporter::export_logs` for `telemetry.logs`. The
[`LogBatch`](../../crates/factory-module-api/src/exporter.rs) carries
`version` 2, `scope` `dev.bruk`, the approved `destination` and 1–64
[workflow records](../../examples/workflow-events/schema.json) in
`records`, within 256 KiB. Each record has its own `schema_version` 1.
Handle missing fields and partial launch snapshots. Preserve nanoseconds,
units, IDs, provenance and optional trace context. See the
[field map](../workflows/events.md#read-a-log-record).

Return a [batch acknowledgement](#handle-a-batch) in `Ok`. If your module
cannot confirm delivery, return `Err(ModuleError::Interrupted)`. Bruk counts
missing acknowledgements as uncertain and skips retries for that module call.
To forward OTLP JSON
to the approved endpoint without credentials, return
`Ok(Ack::Post { json: batch.otlp_json() })`. Bruk checks the collector’s Logs
response. For your own service, use your module’s credential and acknowledge
the delivery yourself. Deduplicate by run and event ID. Implement
`telemetry.flush_logs` and `telemetry.shutdown_logs` for buffered work.
The Rust defaults do nothing. Logs delivery and cleanup can run concurrently
with other signals. Keep their state separate and honor cancellation.

## Handle a batch

`telemetry.export` receives a version, resource, instrumentation scope
`dev.bruk`, approved destination and up to 64 records within 256 KiB.
Each record has a `signal` of `trace` or `metric` and a typed `record`.
The [public types](../../crates/factory-module-api/src/telemetry.rs)
and [wire schema](../../protocol/1.0/rpc.schema.json) define the fields.

Preserve trace IDs (32 lowercase hex characters), span and parent IDs
(16), nanosecond timestamps and event times. A child may precede its
parent. Preserve missing fields. Do not infer a served model from a request.
Use `source`, `confidence`, `incomplete` and the
[accounting rules](../costs/opentelemetry.md#read-usage-once) to distinguish
turn totals from supporting observations.

| Reply status | Effect |
| --- | --- |
| `post` | Supply a JSON string in `json`. Bruk posts it to the approved URL without following redirects. The local example uses this path. |
| `delivered` | Your module already delivered the whole batch. An authenticated module can send using host HTTP and its own credential. |
| `retry` | The whole batch was refused. Optionally supply `after_ms`. Bruk allows three retries with backoff, and declines hints over ten seconds. |
| `partial` | Supply a positive `rejected` count. Bruk won't repeat the accepted work. |
| `unauthorized` or `rejected` | Delivery stops for this batch. Report no secret, response body or stack trace. |

Deduplicate retries at the receiver. A lost response can hide a successful
write. Honor cancellation, handle `telemetry.flush` promptly and release
resources on `telemetry.shutdown`. Pending batches are memory-only and
can be discarded when a grant changes. The host shares a 300 ms final
flush budget across destinations.

For optional viewer actions, implement `telemetry.link`. The request
identifies the approved destination, a previously acknowledged trace
and, for a chat, an optional session ID. Return a URL on the approved
origin or null when unavailable. Encode identifiers and never include
credentials, prompts or private titles.

## Map fields and measurements

Direct OTLP traces and metrics use `service.name`, `service.version` and optional
`deployment.environment.name`. The session maps to `session.id`. Provider
and requested and reported model map to `gen_ai.provider.name`,
`gen_ai.request.model` and `gen_ai.response.model`. Other fields use
`bruk.`, including `bruk.run_id`, `bruk.workflow_version`, `bruk.step_id`,
`bruk.step_execution_id`, `bruk.step_attempt`, `bruk.role`, `bruk.source`,
`bruk.outcome` and `bruk.failure`. The exporter API uses structured
fields. Convert reported micro-USD to USD once at the destination.

Metrics use bounded labels for operation, outcome, provider, reported
model, role and kind where available. There are no trace IDs in metric
labels. Direct OTLP aggregates matching samples per batch with delta
temporality. Counter values add and histogram samples contribute one
observation each. Reset local accumulators on a new subscription.

| Instrument | Type and unit |
| --- | --- |
| `bruk.operation.duration`, `bruk.operation.active` | Histogram in seconds, `s` |
| `bruk.operation.completed`, `bruk.operation.pauses`, `bruk.operation.recovered` | Counter in `{operation}` |
| `bruk.operation.retries` | Counter in `{attempt}` |
| `bruk.command.nonzero` | Counter in `{command}` |
| `bruk.child.concurrent` | Histogram in `{agent}` |
| `bruk.provider.outcome` | Counter in `{turn}` |
| `bruk.usage.tokens` | Counter in `{token}` by token kind |
| `bruk.usage.cost` | Counter in `USD` by reported or estimated kind |
| `bruk.usage.coverage`, `bruk.cost.unknown` | Counter in `{report}` |
