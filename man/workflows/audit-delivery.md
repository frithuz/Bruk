# Manage audit delivery

[Workflow audit evidence](audit-evidence.md) works locally on every new
run. Use this setup to send signed records to your own receiver, even
when diagnostic traces and metrics are off. The configuration contains
no workflow policy, approval rules or publishing credentials. Delivery
works without signing into GitHub in Bruk.

## Set up your own project

Open **Project Settings › General › Audit evidence**. With both switches
off, Bruk keeps signed, redacted evidence on this Mac. To change that
for this project, choose either switch or both, then choose **Save audit
settings**. You can do this without a Git origin or administrator setup.

- **Include Git names and email addresses** adds author and committer
  details from observed commits to new records. Leave delivery off to
  include those details only in local evidence and files you export.
- **Send signed evidence to an OpenTelemetry Logs receiver** sends new
  records with their checkpoints. These can identify accounts, projects,
  runs, work items, revisions, decisions and outcomes. For declared files,
  records can include [version IDs and digests](audit-format.md#match-a-file-to-a-signed-event).
  They include Git names and email addresses only if you enable the first switch.

Audit delivery never grants access to files. Authorizing a
[file destination](publishing-artifacts.md) leaves audit delivery off
unless you or your organization enable it separately.

For delivery, enter your receiver's full OTLP/HTTP JSON URL in **Logs
endpoint**, for example `https://collector.example/v1/logs`. Use HTTPS.
Bruk also accepts HTTP on `127.0.0.1` and `[::1]` for a local receiver.
Keep credentials and query parameters out of the URL. In **Authorization**,
enter the full header value on one line, for example `Bearer <token>`.
Bruk stores that value in Keychain separately for each project and receiver.
Leave the field blank to keep it for the same endpoint. Enter a new value
and save to replace it. Changing the endpoint requires a new value.

**Reload settings** discards unsaved edits. To stop delivery and remove
the saved endpoint and credential, turn off delivery and save. A request
already in flight can finish. Records already queued for that receiver
pause and can resume if you authorize the same destination and evidence
fields again. Earlier local-only records stay local. Switching off Git
details leaves existing signed records intact.

If the card says **Managed by**, the organization's signed settings
control both choices. When Bruk recognizes enrollment it clears your
personal choices. If the project later leaves the organization, choose
your settings again. Runs already enrolled stay bound to that organization.
If Bruk cannot validate the signed settings or identify the repository,
it keeps recording locally and blocks delivery. Correct the problem and
choose **Reload settings**.

## Enroll repositories

For managed projects, an administrator can enable
Git author and committer details, delivery, or both for selected
repositories. No workflow definition can authorize delivery. Check
**Project Settings › General › Audit evidence** for the current issuer,
revision, host, repository ID and destination.

1. On a managed Mac, install the administrator's Ed25519 **public** keys
   in `/Library/Application Support/Bruk/audit-issuers.json`. Use a JSON
   object mapping each issuer name to its 32-byte raw key as 64 hex
   digits. Distribute this file separately and protect it from changes
   by the user, workflows and modules. Keep private keys off the Mac.
2. For each host, verify the repository ID and all current origin names
   against your repository service. Sign a policy like this one with
   your own issuer key. Set `expires_at` to the UTC expiry in Unix seconds.

```json
{
  "schema": 1,
  "issuer": "org",
  "revision": 3,
  "expires_at": 1893456000,
  "repositories": [
    {
      "host": "github.com",
      "id": "42",
      "aliases": ["acme/test", "acme/renamed"],
      "git_identity": false,
      "endpoint": "https://collector.example/v1/logs"
    }
  ]
}
```

3. Sign the exact UTF-8 JSON bytes with Ed25519. In the Bruk folder,
   install `Evidence/settings.json` with two fields. Put those same
   bytes, decoded as a JSON string, in `body` and the 64-byte signature
   in `signature` as 128 hex digits. Keep both files under 256 KiB.
   Use regular files and replace them atomically. Never embed credentials.
   Omit `endpoint` to keep evidence local. Only `git_identity: true`
   permits names and email addresses from commit metadata.
4. For delivery, provision a login Keychain generic password under
   service `dev.frithuz.bruk.audit` with account
   `logs:<profile UUID>:<endpoint digest>`. The UUID is the
   `secret_store_instance_id` value in the `app_settings` table of this
   profile's `bruk.db`. The digest is lowercase hex SHA-256 of the exact
   UTF-8 endpoint without a trailing newline. Store the complete HTTP
   Authorization value as the password. Replace it in place to rotate it.
   Use an authenticated HTTPS OTLP/HTTP JSON receiver at `/v1/logs`.
   Numeric loopback also permits HTTP. Bruk requires a credential for
   both and follows no redirects.

Bruk matches the checkout's single Git origin to a signed host and
`owner/repository` alias, case-insensitively, for linked and cloned
repositories alike. HTTPS, SSH and `git@host:owner/repo.git` forms work
without network access. The ID comes from the administrator's binding.
Bruk cannot detect a reused name, a spoofed checkout or a transfer on
the hosting service from this offline information alone. Keep the roster
current. During a rename, list both names for the same ID and remove an
old name before it can be reassigned. A run stays bound to its first
enrolled issuer, host and repository ID.

Increase the positive revision on every change. For issuer key rotation,
replace the pinned public key and sign a higher revision under the same
issuer. An unknown issuer, invalid signature, expired policy, conflicting
aliases, older revision or changed bytes at the same revision leaves
recording local. Bruk remembers the highest valid revision per issuer
in the profile. Restoring or discarding that database can discard that
protection. Keep an independent configuration history.

## Check delivery

Under **Audit evidence**, choose **Refresh** to check the run's local
coverage and receiver status. The audit Logs signal works independently
of [OpenTelemetry traces and metrics](../costs/opentelemetry.md) and
[workflow Logs](events.md). Use separate endpoints when your audit
collector should receive only signed evidence.
Those switches and **Stop all** do not govern these records.

- **Queued or pending** means a handoff still needs confirmation. Check
  connectivity, receiver health, Keychain and the project settings. Bruk
  retries transient failures with backoff and resumes after restart.
  The run can finish while its records are still waiting.
- **Paused** means the current settings do not authorize those records.
  Check the destination and whether Git details are allowed. You can
  still export a local file.
- **Access denied** requires a new credential. Bruk will not repeat a
  rejected request with the same credential.
- **Partial acceptance** gives a rejected count and the affected batch
  and sequence range. The receiver does not identify individual records.
  Reconcile the entire batch with your own copy. Bruk does not replay a
  partial or permanently rejected batch. Check a malformed or missing
  acknowledgement with the receiver before assuming success.
- **Receiver accepted** means the configured endpoint acknowledged the
  records. Your organization verifies onward delivery and retention.

Bruk queues every in-scope event with its checkpoint. Previously local
records do not enter a new queue. Changing the destination never sends
pending records to a different receiver. Restore authorization for the
original endpoint and profile or use the local file for reconciliation.
Administrators can remove the endpoint in a higher signed revision to
pause that route.
Requests already in flight may finish. Export before removing a project
or resetting Bruk. Either action can delete unresolved records.

For [OTLP/HTTP Logs](https://opentelemetry.io/docs/specs/otlp/), select
`service.name = Bruk` and scope `bruk.audit` version `1`. Each
`body.stringValue` contains exactly one signed string from the file's
`records` array. Deduplicate by `bruk.event_id` and order by
`bruk.sequence` within `bruk.run_id`. A lost acknowledgement can cause
duplicates. `bruk.batch_id` identifies the request, which can change on
retry. Compare these transport attributes with the signed contents.
The event and recording times map to `timeUnixNano` and
`observedTimeUnixNano` with millisecond precision. Available trace and
span IDs support correlation. No transcript or general log is included.

## Retire a profile

Keep any required exports and [trusted public keys](audit-format.md#key-distribution-and-rotation)
before removing a project or resetting Bruk. Removing a project deletes
its personal settings and schedules its receiver credential for removal
from Keychain. If Keychain is locked, Bruk retries at startup. Reset
removes the profile's signing key and personal receiver credentials.
Retire the administrator-provisioned receiver entry and
signed settings separately. A new profile uses a new receiver credential
reference. Confirming that a database was copied gives it a new signing
key reference and clears personal audit choices. Confirming a move keeps
the existing reference and settings.
