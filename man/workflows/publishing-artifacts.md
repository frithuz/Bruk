# Choose what an archive can receive

Bruk keeps workflow files local by default. Installing a module, enabling
OpenTelemetry or granting agent or [audit access](audit-delivery.md) gives
an archive no access to files. A workflow cannot approve its own exports.
For a copy you can share without a module, use [offline export](exporting-artifacts.md).

## Review one destination

1. In **Settings › Modules**, enable an artifact exporter you trust. Configure
   its destination in that module's settings. Use the credential picker when
   the module requires a secret. For an S3 bucket, see
   [Langfuse S3 publishing](../costs/langfuse.md#publish-artifacts-to-s3).
2. Under **Artifact access**, select the project. Check the profile, project,
   module, destination, recipient ID and endpoint. Repeat the review for
   each project and destination.
3. Choose at least one kind. Bruk uses the declared media type. **JSON reports**
   includes JSON and types ending in `+json`. **Text files** covers remaining
   text types. **All other formats** includes binary files.
4. Review the inventory and any extra fields you want to send. Leave
   **Include original file contents** off to share just the inventory.
5. For individual sends, leave **Automatically send every new matching version**
   off. Turning it on includes each new revision and retry, including files from
   failed attempts and versions still awaiting review.
6. Choose **Approve access** to save. This sends no earlier versions. To send
   one, choose **Choose an existing version…**, check the run, name and exact
   version ID, then choose **Send version**.

## What leaves the Mac

The inventory contains opaque version and delivery IDs, byte count and SHA-256.
A recipient can recognize matching bytes by their digest. You can add a known
media type and schema version. Bruk omits custom media labels it does not
recognize. With separately approved workflow traces to the same module, you
can also include producer, reviewer and consumer roles with opaque run and
step IDs. Approving the archive never starts a telemetry subscription.
For modules that support it, a separate choice lets the trace project
receive object references. Review [Langfuse file links](../costs/langfuse.md#open-files-from-a-trace)
before enabling them.

Local filenames, paths, commands, notes, credentials, run configuration and
machine details stay out of this inventory. An original file can contain any
of these, including private text from an agent reply. Bruk blocks files
matching known credentials. Checks can miss short, unfamiliar or encoded
secrets and cannot determine whether text or binary data is private. Inspect
sensitive files locally and use individual sends when you need to check
each one. A module with permission to read a file can retain a copy.

## Check one version

In [Activity](following-a-run.md#activity), open **Local files** for the
step, or pick the project under **Artifact
access** in the module's settings. **Archive delivery** shows the version ID,
module, recipient ID, payload and last attempt in UTC. Match the recipient
ID with the destination you reviewed. **Refresh** checks local records
without sending anything. If you change the recipient or endpoint, Settings
marks earlier deliveries to it as **Previous destination**.

Only **Confirmed** means the archive acknowledged the listed delivery.
**Inventory only** says nothing about the file contents. A completed run,
an OpenTelemetry acknowledgement or delivered audit evidence cannot confirm
an archive copy.

- **Local only** means Bruk has no delivery record for this selection.
  Use **Choose an existing version…** to send it after reviewing access.
- **Queued** and **In progress** let you **Cancel delivery**. A request
  already in progress may have reached the destination.
- For **Rejected**, **Retries exhausted** or **Cancelled**, check access,
  credentials and the destination. **Retry** queues just that item with
  its original delivery ID. Bruk rechecks permission and the source.
- For **Partial** or **Unknown**, check what arrived first. **Review retry…**
  explains the risk. **Go back** leaves the delivery alone. **Send again**
  authorizes another attempt, which could create a duplicate.
- For **Unavailable**, check the original file. An expired file cannot be
  retried. Expiration leaves earlier delivery confirmations intact.

## If delivery stops

**Send version** queues the exact version you selected. Each destination has
its own delivery record. A workflow can finish and OpenTelemetry can send
its batches while an archive is offline. Bruk sends one version at a time
and keeps at most 128 pending deliveries per profile. If the queue fills,
additional versions stay local. You can select them again when space opens.

Reopening the profile resumes queued deliveries. Bruk checks the destination
and your approval again, uses the current credential and verifies each file
against its original checksum. A temporary failure that accepted nothing
gets up to three retries. An expired or changed file cannot be sent in place
of the original.

After an interruption, Bruk checks for a saved confirmation. It skips
confirmed versions and leaves uncertain or partial deliveries for review.
Revoking access during an upload can leave its outcome uncertain if
the destination accepted the file before Bruk received confirmation.
Check what reached the destination before trying to send another copy.

## Change or stop access

Choose **Revoke access** to stop further sends and close active readers.
A different recipient or broader scope needs a new approval. Review the
destination again after changing the configuration. Disabling the module
stops its transfers. Versions captured while it is off stay local until
you send them individually. Removing an external module clears its approvals.
If you included execution IDs, withdrawing access to workflow traces stops
those transfers too. Exports without execution IDs remain independent.

Revocation and [local cleanup](README.md#keeping-local-artifacts) cannot
recall bytes already sent. Check the destination's access and retention
rules before sharing.
