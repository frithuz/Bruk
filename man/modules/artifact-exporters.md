# Write an artifact exporter

An artifact exporter publishes an approved version of a workflow file and
its integrity manifest. Bruk keeps the original locally. Your module owns
the destination settings, transfer protocol and verification of the remote
copy. Automatic delivery starts off. Neither installing the module nor enabling
[OpenTelemetry](exporters.md) sends files. Bruk shows its own
[Artifact access](../workflows/publishing-artifacts.md) controls below
your module settings. Only the user can approve individual or automatic
delivery for the selected project and destination.

## Try the standalone exporter

Run [Local file archive](../../examples/native-module/archive/README.md)
with a disposable HTTP receiver. The [Rust example](../../examples/native-module/examples/archive.rs)
reads its own port setting and streams a version in chunks through the SDK.
It works with Langfuse off and needs no changes to Bruk or the workflow.

From the checkout root, run `pnpm module:receive archive` to listen on
`127.0.0.1` port 4320. To use a different port, pass `--port` and set the
same port in **Local file archive**. Use synthetic data. Look for
**Inventory** after sending a manifest and **Verified file** after sending
the original and confirming its length and digest. Press Control-C to
stop the receiver and discard its in-memory copies.

To run the [archive protocol checks](../../examples/native-module/archive/README.md#try-a-single-version)
offline, use `pnpm module:archive`. It builds the example and tests the
executable with simulated file reads and HTTP requests. No server is
required.

Follow the [setup for the 13 packaged cases](../../examples/native-module/archive/README.md#verify-both-exporters-in-packaged-bruk-dev)
to test with Bruk Dev and disposable loopback services. Run
`pnpm module:archive:packaged` for eleven cases covering the SDK exporter,
the Langfuse bucket, restart, cancellation and changes to permissions.
These cases need no Collector. Compare the deliveries with the same
[portable manifest](../workflows/exporting-artifacts.md#read-the-manifest).

Run `pnpm module:archive:collector` for two more cases. In **logs**, the
exporter receives both files while workflow events go to the Collector.
In **capture**, the exporter gets inventory only. Verify that the bucket
receives only the approved plan and that the inventory excludes machine
details and agent replies.

## Register the exporter

Use module API 0.8 and [protocol 1.0](protocol.md). Include
`artifact.export.v1` in both feature lists in `module.json` and pass both
lists to `run_with_features`. Include these fields in the manifest,
adjusting the network host for your service.

```json
{
  "capabilities": [
    {"kind": "artifact_export"},
    {"kind": "settings"},
    {"kind": "secrets"},
    {"kind": "network", "hosts": ["example.test"]}
  ],
  "contributions": {
    "settings_pane": true,
    "artifact_exporter": {"version": 1, "contents": true}
  }
}
```

Echo the exact `artifact_exporter` declaration in `module.init`. Set
`contents` to `false` for an inventory-only destination. Every exporter
must accept inventory without file access. In Rust, request
`Capability::ArtifactExport`, use `ModuleManifest::with_artifact_exporter`
and return your [handler](../../crates/factory-module-api/src/artifact.rs)
from `Module::artifact_exporter`. Leave the method at its default for
modules without this contribution. Bruk and the executable must agree on
the protocol major and negotiate the lower minor. The host must support
your requested module API and every required feature. If initialization
fails, check those versions and compare the packaged feature lists and
contribution with the executable's registration. Run the
[conformance check](testing.md) again before granting access.

Configure the service in your [settings pane](settings-panes.md). Use the
[host services](host-services.md) for secret selection and network access.
Return `null` from `artifact.destination` while unconfigured. Otherwise
return a stable public `id`, a display `label` and, for a network destination,
the public `endpoint`. The ID takes 1–128 ASCII letters, digits or
`._~-`. Keep the label within 256 UTF-8 bytes. Use HTTPS or, for a local
test receiver, HTTP on the loopback address. Omit credentials, query
strings and fragments. Change the ID when the recipient changes, including
an account or folder change behind an unchanged URL. Bruk rechecks the
offer before delivery. Compare it with your current configuration before
writing and never redirect queued work to a different destination.

Bruk checks access before accepting a version for delivery and again at
dispatch. Use the context passed to the handler for credentials and HTTP.
In-process and SDK handlers can send to the approved endpoint and its
descendant paths, without redirects. A local destination has no HTTP access
through this context. Report a typed outcome. The delivery context discards
free-form log messages. Never retain a context to bypass these checks.

## Handle one version

Read the [example request](../../protocol/1.0/examples/artifact-export.json)
and [wire schema](../../protocol/1.0/rpc.schema.json).
`artifact.export` supplies one `delivery` with a stable `delivery_id`, the
approved destination and a manifest. Deduplicate retries by delivery ID.
Keep versions distinct even when their hashes match. Preserve the
`version_id`, `byte_count` and SHA-256 digest. Format and execution fields
may be absent. The manifest excludes local names, paths, machine details
and workflow events.

When `reader` is absent, publish only the inventory. Otherwise call
`Reader::next_chunk` until the result is empty. Over JSON-RPC, request
`callback.artifact_read` with `{"handle":7,"value":{}}` for the example
reader. Wait for each reply before requesting the next. Each reply is a
base64 string representing the next 64 KiB, the final shorter chunk or
the empty string at EOF. A read has a five-second deadline. The maximum
version size is 8 MiB. Check the count and digest before confirming the
copy. The host grants one pass and exposes no seek, path or listing call.

Bruk allows two minutes per delivery and five seconds for destination
lookup and receipt restoration. Pass the cancellation token to host HTTP
calls and stop promptly when cancelled. The reader expires at return,
timeout, cancellation, revocation or module disablement. Bytes already
sent cannot be recalled. A missing acknowledgement, including a timeout,
leaves the remote outcome uncertain.

| Reply `status` | Meaning |
| --- | --- |
| `confirmed` | The requested inventory or verified file and manifest reached the destination. |
| `retryable` | Nothing was accepted and retrying is safe. |
| `rejected` | The destination refused this item. |
| `partial` | Only part of the item was accepted. Report incomplete coverage in the manifest. |
| `cancelled` | The operation stopped on cancellation. |
| `unknown` | Acceptance is uncertain. Verify before repeating a write. |

Bruk tracks each recipient and version separately. Only `retryable`
requests an automatic retry. Bruk waits 1, 5 and 30 seconds before the
three retries, keeping the same delivery ID across restarts. Resolve
credentials afresh for each call. For an ambiguous network failure,
check the destination for the exact version and digest before confirming.
If you cannot tell what arrived, return `unknown`. A lost acknowledgement
without a saved receipt never triggers a blind repeat.

## Recover a receipt

A confirmed file reply may include `receipt`, an opaque identifier of
1–2048 ASCII letters, digits or `._~-`. Do not include paths, credentials,
private filenames, URLs or diagnostic text. Use a safe encoding for
structured identifiers. Encoding cannot protect secrets. Bruk rejects an
unsafe receipt and keeps confirmed file receipts private to the profile,
module, destination, version and digest. Inventory cannot confirm an upload.

On renewed access, `artifact.restore` can supply the original delivery ID,
currently permitted manifest and confirmed receipt after restart. Implement
`Exporter::restore` to recover your reference. Return `null` on success.
This call has no reader and must never upload the file again.

For a module with an independently approved trace exporter and permission
to correlate, `manifest.executions` can include up to 128 references for
producing, reviewing and consuming steps. Match `run_id` and
`step_execution_id` against the same fields on your workflow traces.
A retry has a distinct execution reference. Use only the receipt for the
exact version. File access confers no trace subscription and trace access
confers no file reader.

## Link to a workflow trace

An in-process exporter implementing both contributions can return
[`ArtifactLinks`](../../crates/factory-module-api/src/exporter.rs) from
`exporter::Exporter::artifact_links`. This has a separate, per-project
permission for the exact archive and trace destinations. The host supplies
only the same module's confirmed content receipts and matching executions,
outside the trace batch. Validate your receipt, version, digest and current
destinations. Recheck cancellation and revocation just before sending.
Keep object references out of shared telemetry records.

Use `export_linked` for the original batch. If confirmation arrives after
the host receives a positive trace acknowledgement, `attach` receives
the original step's end time and opaque execution IDs. Send a single
zero-duration child with a deterministic ID, without replaying the step
or its usage. Return `Retry` only after an explicit refusal. Protocol 1.0
executables continue to receive their existing requests unchanged.
