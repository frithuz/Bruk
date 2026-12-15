# Choose what an archive can receive

Bruk keeps workflow files local by default. Installing a module, enabling
OpenTelemetry or granting agent or [audit access](audit-delivery.md) gives
an archive no access to files. A workflow cannot approve its own exports.
For a copy you can share without a module, use [offline export](exporting-artifacts.md).

## Review one destination

1. In **Settings › Modules**, enable an artifact exporter you trust. Configure
   its destination in that module's settings. Use the credential picker when
   the module requires a secret.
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

Local filenames, paths, commands, notes, credentials, run configuration and
machine details stay out of this inventory. An original file can contain any
of these, including private text from an agent reply. Bruk blocks files
matching known credentials. Checks can miss short, unfamiliar or encoded
secrets and cannot determine whether text or binary data is private. Inspect
sensitive files locally and use individual sends when you need to check
each one. A module with permission to read a file can retain a copy.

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
