# Publish a workflow file to a local HTTP receiver

[Local file archive](../examples/archive.rs) is a standalone Rust SDK module.
It has its own [manifest](module.json) and settings pane, with no telemetry
contribution or S3 dependency. The [receiver](../../../crates/factory-test-support/src/bin/module-receive/archive.rs)
binds to IPv4 loopback and keeps up to 16 deliveries in memory.
Stop it to erase them. This example has no authentication or persistence.
Use synthetic files in a test profile.

## Try a single version

From the checkout root with workspace dependencies installed, choose a
fresh output directory and run

```sh
pnpm module:package --example archive target/archive-demo
pnpm module:check target/archive-demo/acme.archive
BRUK_TEST_ARCHIVE="$PWD/target/archive-demo/acme.archive" pnpm module:archive
pnpm module:receive archive
```

For just the offline [archive checks](../../../crates/factory-test-support/tests/archive_sdk.rs),
run `pnpm module:archive`. It builds the standalone example in a temporary
directory. Setting `BRUK_TEST_ARCHIVE` selects an existing package instead.
Use only a package you trust. The test starts its executable over stdio,
answers settings and file reads, and checks each HTTP request in memory.
It needs no server, desktop, bucket or Collector. It covers negotiation,
inventory, a 64 KiB chunk followed by a short chunk, early EOF, changed
bytes, retries and receipt restoration. A changed destination or receipt
must fail to restore.

Keep the receiver running at `http://127.0.0.1:4320/archive`. To change
ports, run `pnpm module:receive archive --port 4321` and set the same port in
the module. Each request has a 64 KiB body limit and a ten-second read
deadline. A file can contain up to 8 MiB. The terminal shows confirmed
versions, byte counts and checksums. Request headers and file contents
stay out of the output.

1. In **Settings › Modules**, install `target/archive-demo/acme.archive.zip`.
   Review its settings, artifact and loopback permissions. Leave Langfuse,
   OpenTelemetry and audit delivery off.
2. In **Local file archive**, set **HTTP port** to **4320** and save it.
   Check that the recipient is `loopback.4320`. Use the same port on both
   sides if you change it. The module offers no recipient with an empty port.
3. Under **Artifact access**, choose the project and **JSON reports**. Keep
   automatic delivery off. Approve access, choose an existing version and
   click **Send version**. Expect **Inventory** with its version ID, byte
   count and SHA-256 in the terminal.
4. Check the original locally. Enable **Include original file contents**,
   approve again and send the same version. Expect **Verified file** with
   the same identity and digest. Compare it with a verified
   [offline package](../../../man/workflows/exporting-artifacts.md).
   Revoke access before stopping the receiver with Control-C.

## What the module does

Bruk negotiates module API 0.11, protocol 1.0 and the required
`artifact.export.v1` feature. The module re-reads the port on each call.
For original files it sends one binary PUT to
`/archive/<delivery_id>/<byte_offset>` per reader chunk. The receiver accepts
a repeated chunk only at the same offset with identical length and bytes.
After checking the length and digest, the module POSTs a JSON record to
`/archive/<delivery_id>`. An inventory skips all PUTs.

The record has `version` 1, a `contents` boolean and the approved `artifact`
manifest. The receiver checks staged data before acknowledging a file.
Repeating the same commit returns the same digest. Changing the record
for an accepted delivery results in HTTP 409.
Only a 201 with the expected digest confirms this commit. A file receipt
binds the delivery ID, version ID and digest. Restoring it checks the current
destination and those IDs without repeating a write. Confirmation records a
past acknowledgement. It does not make this in-memory receiver durable.

A 503 before acceptance requests a safe retry. A refused commit after staging
leaves a partial delivery. A lost or malformed response leaves it unknown.
Check the receiver before choosing **Review retry…**. If the port changes,
review access again. If a setting or registration is missing, compare
`module.json` with `Module::manifest` and rerun the protocol check.
See [Write an artifact exporter](../../../man/modules/artifact-exporters.md)
for limits, deadlines, grants and retry policy.

## Verify both exporters in packaged Bruk Dev

On macOS, follow the [build instructions](../../../docs/building.md).
Use the system curl with SigV4 support for the bucket checks. The frozen
install supplies RustFS and OpenTelemetry Collector Contrib and starts no
services. From the checkout root, run the offline SDK check first.

```sh
pnpm install --frozen-lockfile
pnpm module:archive
```

The 13 packaged cases use a signed Bruk Dev app. Skip `pnpm package` if
your app and receipt are current. The checks refuse a stale or changed
bundle. Run the eleven cases that need no Collector with

```sh
pnpm package
pnpm module:archive:packaged
```

Run **logs** and **capture** separately with the same pinned
`node_modules/.bin/otelcol-contrib` as the
[workflow event check](../../workflow-events/collector/README.md#run-the-check).

```sh
pnpm module:archive:collector
```

The test builds the example independently and connects
its standard streams to a fixed loopback bridge in the temporary package.
Each case runs the [shared plan and test cycle](../../artifacts/README.md)
in a fresh temporary home with in-memory credentials and no audit delivery.
The headless desktop restarts at the second review and again after completion.
It opens the saved files after checkout cleanup and saves the approved
second plan and passing report with **Export versions…**.

For the bucket checks, the exercise enters the endpoint, bucket and prefix
in **Settings › Modules › Langfuse**, uses the default signing region
and picks the disposable credential in that pane.
An independent curl client lists and downloads every object.
The [offline verifier](../../../man/workflows/exporting-artifacts.md#verify-a-package)
checks the two selected files. The exercise compares their IDs, byte counts,
checksums and bytes with the actual SDK requests, restored receipts and
downloaded objects. It discards the temporary homes, test credentials,
bucket and captured data on exit. Expect two files verified offline in each
case. Both Collector cases should report 27 Logs. Expect two restored SDK
file receipts in **logs** and one bucket receipt in **capture**.

| Case | Expected observation |
| --- | --- |
| off | Only the offline package. Remote delivery, telemetry and audit delivery stay off. |
| files, inventory | Langfuse stays off. The SDK receives both selected versions, with two file receipts or no file readers and no receipts. |
| logs | Both files reach HTTP. An independent Collector receives 27 Logs, including the launch. No telemetry call reaches the artifact handler. |
| both | Without trace credentials, Langfuse sends only the plan to RustFS. The SDK sends only the report. |
| capture | With reply capture enabled, RustFS receives the approved plan. The SDK receives inventory for that same plan and the report, with no reader or file receipt. The Collector sees the synthetic machine snapshot and no declared replies. Archive manifests contain only the approved fields. |
| traces | A loopback Langfuse endpoint gets traces. The configured bucket stays empty with publishing off. |
| disable | Disable Langfuse after RustFS accepts its initial manifest. Coverage stays incomplete. The other exporter finishes the report. |
| failure | The receiver refuses the first report request, then refuses the commit after staging. After restart, explicitly retry only the partial report. The confirmed plan is never replayed. |
| cancel, restart | Interrupt an in-flight report. Its result remains unknown with no automatic repeat. |
| change, revoke | Change the port or revoke permission during a report. The queued plan is cancelled before its first send. No data reaches the new destination. |

For analysis using only Collector data, see the
[SQLite examples for BRUK-672](../../workflow-events/queries/README.md).
[Langfuse trace links](../../../man/costs/langfuse.md#open-files-from-a-trace)
have their own permission and separate checks.
