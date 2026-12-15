# Verify an evidence file

An [audit export](audit-evidence.md) is a UTF-8 JSON document. Each
record is a self-contained string shared with [OTLP Logs](audit-delivery.md).
A consumer can verify it without the originating Mac, a live repository
or the original workflow. The organization supplies its own verifier,
trust store and retained checkpoints.

The [JSON Schema](https://github.com/frithuz/Bruk/blob/main/examples/audit/schema.json)
defines the package and its embedded documents. Apply the nested schemas
after decoding each JSON string. Some validators treat `contentSchema`
as documentation. Reject duplicate property names and unsupported format
versions before interpreting evidence. New actions and optional string
fields can appear within v1. Preserve unknowns and require a new version
for changes to existing meanings, encoding or signature inputs.

## File layout

| Document | Meaning |
| --- | --- |
| `bruk.audit.v1` | A signed `manifest` and an ordered array of `records` strings. |
| `bruk.manifest.v1` | Run, export account and time, signer, expected count, chain head, coverage, outcome, redactions, gaps and a checksum per embedded record. |
| Record | One compact JSON object with an `event` string and a signed `checkpoint`. |
| `bruk.event.v1` | An observation, the previous event digest and correlation fields. |
| `bruk.checkpoint.v1` | Run, signer, first and last sequence, count, chain head, state and outcome. |

Each signed object contains three strings. `body` holds the exact JSON
text covered by Ed25519. `signature` is the raw 64-byte signature in
lowercase hexadecimal. `public_key` is the raw 32-byte Ed25519 public
key in the same encoding. `key_id` in the signed body is lowercase hex
SHA-256 of the raw public key bytes. A manifest may use a newer key than
the events it covers.

For each byte string, undo exactly one surrounding JSON string encoding
and use the resulting text as UTF-8, with no byte order mark, added
newline, normalization or pretty printing. Do not parse and reserialize
before hashing. Bruk writes compact event JSON in the schema's property
order. It writes actor properties in the order `kind`, `id`, `source`,
`verification`, sorts `fields` by ascending key, omits absent trace and
span IDs, and uses decimal integers without padding. It escapes quotes,
backslashes and JSON control characters and emits other Unicode characters
directly. The outer file's indentation is immaterial.

## Verify coverage and signatures

1. Decode the manifest body and check the run ID and version. Match its
   key ID and public key against your trusted keys. Verify the Ed25519
   signature over the exact body bytes, without prehashing. Compare the
   record array length with the signed checksum list. Match each record's
   SHA-256 digest to the corresponding entry before decoding it.
2. For record number `n`, starting at 1, verify the checkpoint body
   and signer in the same way. Require the same run ID throughout, a
   consistent project ID and matching event and checkpoint key IDs.
   Require `first = 1`, `last = count = n` and matching event and
   manifest entry sequence numbers. The event ID is hex SHA-256 of the
   UTF-8 text `bruk.event.v1/<run_id>/<n>` with the actual ID and
   unpadded decimal sequence substituted.
3. Hash the exact event bytes with SHA-256. The lowercase hex result
   must equal the checkpoint's `head` and the next event's `previous`.
   The first `previous` is 64 zeros. For complete coverage require the
   final count and head to match `expected_count` and `chain_head`.
   Check the last signed state and outcome against the manifest.
4. Compare each previously retained checkpoint for this run with the
   corresponding signed checkpoint at that sequence. A smaller export,
   a different head or a conflicting signed body needs investigation.
   A valid earlier prefix can still be stale. Reject an unexpected
   signer even if its signature is mathematically valid.
5. Keep new verified checkpoints independently. An `open`, `held` or
   `interrupted` checkpoint has no final outcome. A `sealed` checkpoint
   gives `succeeded`, `failed` or `stopped`. An explicit retry after a
   failed step can extend the chain while retaining that earlier seal.
   A preview taken before a retry still represents its original prefix.

An `incomplete` manifest lists known gaps. Invalid records are omitted
without renumbering survivors. A storage error, unavailable signing key
or older history can also leave a gap. Verify surviving signatures
individually and do not claim continuous coverage. Bruk cannot recreate
actions from old transcripts. File saves are recorded separately with
their digest and outcome. Previewing or saving a file never appends to
the run's chain.

## Interpret an observation

`time_ms` is the observation time and `recorded_ms` the time Bruk
prepared the durable record. `exported_ms` is when Bruk created the
preview. All use UTC Unix milliseconds on the Mac's clock. A checkpoint
can record buffered observations later than the underlying action.
Sequence defines order even if the clock changes. Establish trusted time
independently.

- `project_id` is scoped to a Bruk database. `run_id` identifies the
  run. `configuration` is `local` for the default settings,
  `personal/<revision>` for personal choices within this project,
  `<issuer>@<revision>` for signed organization settings or `invalid`
  for a settings problem. Configuration observations include the Git
  identity choice, the destination digest when configured and the
  repository host and ID when enrolled. Personal choices establish
  no organization identity.
- `fields` contains strings. Join `tracker`, `work_kind` and
  `work_number` within the project. Use `workflow_digest` to compare
  frozen definitions and `node_path`, `invocation`, `attempt`,
  `operation_id` and `suboperation_id` to follow execution. Lane
  names and child IDs distinguish concurrent activity.
- `action` and `target` describe what Bruk observed. A request or
  dispatch can have an unknown outcome. Its existence does not imply
  execution. Read results, cancellations and recovery observations
  separately. Agent-reported outcomes are claims. Missing fields are
  unknown or withheld. Do not turn missing checks into passes.
- Match `gate_id` across the snapshot and answer. `decision_kind`
  distinguishes built-in approval, custom choices and lane selection.
  A custom ID named `approve` has only its workflow-defined meaning.
  Permission requests and results use a hashed prompt ID. Their tool
  IDs are also hashed. A held answer retains its original observation.
- Follow [checks, review and publication](audit-evidence.md#checks-review-and-publication)
  through the candidate, dirty snapshot, remote ref, pushed commit,
  repository and PR head. The hash of the lowercased push repository
  name, when available, is a hint. It cannot replace a stable ID.
  Trace and span IDs are optional correlation aids.

## Match a file to a signed event

Events for steps with declared files can include the following optional
strings in `fields`. Each suffix `N` starts at 1 and follows sorted port
names within that group in the frozen definition. The names stay private.

| Field | Meaning |
| --- | --- |
| `artifact_output_N` on `operation.result` | The original captured for this producer and attempt and returned in its result. For a version forwarded by a composite, look up the original producer's result. |
| `artifact_input_N` on `operation.dispatch` | Bruk supplied this verified input to the attempt. A dispatch alone cannot show whether the step read it. A composite or a step without a dispatch can carry input fields on `operation.result`. |
| `artifact_review_N` on `operation.dispatch` and `gate.answer` | The file bound to this review. Match the `gate_id` and `attempt` with the presentation and decision. Only the answer records the choice. |

A reference has the form `original:<version_id>:sha256:<digest>`. Match
the lowercase UUID and the 64 lowercase hexadecimal digits to
`version_id` and `sha256` in the [file manifest](exporting-artifacts.md#read-the-manifest).
Use the signed run ID and attempt to check the manifest's `run_ref` and
`attempt_ref` for the producer. For an answer, check the gate attempt in
`review_refs`. Bruk preserves canonical UUIDs and run IDs of the form
`run-<uuid>`. For other IDs the manifest uses lowercase hex SHA-256 of
the UTF-8 string `bruk.execution.v1:<id>`.

`missing` means Bruk could not establish the binding, including when an
optional file was absent. `withheld` means the capture was flagged as
sensitive. An absent field, including in older evidence, establishes no
link. Never fill a gap with another attempt's version. The signed digest
covers the original bytes. Track any conversion or redaction separately
with its own digest. Expiry leaves earlier signed references intact.

## Actors and privacy

Each actor has a kind, reference, source and verification status.
A local account reference hashes the UTF-8 prefix `bruk.account.v1`,
the Mac's raw 16-byte host UUID and the four-byte big-endian effective
UID together, in that order. The source is `macos.euid`. The OS
identity is observed, with no lookup of a display name. A shared account
or a reused UID does not establish a person's identity. Missing attribution
is explicit. An intake rule, a tracker requester, Bruk's service, an
agent and a manual decision maker can all differ.

Agent and module observations can identify a definition and revision,
provider, session digest, parent, module version and requested model.
Only an observed confirmation supports a confirmed model. Git author
and committer names and emails, when permitted, are self-declared
metadata. A Git signature's status is separate from the identity of
the publisher and the checkpoint signer. An authenticated GitHub CLI
user applies to that observed publication context only.

The record omits credentials, prompts, command arguments, notes, tool
output, transcripts and patches. Digests and identifiers can still
identify a repository, person or predictable value. Protect the file
and receiver accordingly. Inspect the preview before sharing.

## Key distribution and rotation

Persistent desktop profiles use a separate login Keychain entry under
`dev.frithuz.bruk.audit`. The account is the `signing:` reference in
the profile's `audit_key` table. Workflows and modules receive no key.
Temporary sessions use temporary keys. If the persistent key is
unavailable, Bruk can sign with a temporary key and flags the gap.
Unlock Keychain or resolve a pending database move or copy, then reopen
Bruk. Retain any earlier records with their original signer.

During trusted provisioning, export a controlled first run and verify
the profile and Mac independently. Register the public key and its
fingerprint in an administrator-controlled trust store. Distribute
those public values separately from evidence and from the issuer keys
used for settings. To rotate, close Bruk, retain the old public key and
checkpoints, and retire that signing entry using Keychain management.
On the next run Bruk creates a fresh signing key. Authenticate and
distribute its public key before accepting it. Record the cutover and
any revocation in your own systems.

A local signature protects the signed bytes. A compromised Mac, signing
key or administrator can produce misleading evidence. Without a prior
independent copy, a consumer cannot detect wholesale replacement of
history. Even with one, later unretained events can disappear. A receipt
from a receiver does not establish durable archival.

## Test vectors

The [synthetic files](https://github.com/frithuz/Bruk/tree/main/examples/audit)
use deliberately public test keys. The first four events use the
32-byte seed consisting entirely of hex `01`. The remaining events
and manifest use hex `02` repeated 32 times. Never trust these keys in
production.

| Example | Count | Expected final chain head |
| --- | ---: | --- |
| [Fix issue](https://github.com/frithuz/Bruk/blob/main/examples/audit/fix-issue.json) | 24 | `d0db312c9cc892e77eb6602b76f93870ca78e89955eccf1b43263117dbf7bbb0` |
| [PR before CI](https://github.com/frithuz/Bruk/blob/main/examples/audit/pr-before-ci.json) | 9 | `b308f6a918f72b023e1a0b8f1a754dca4ccdd4d36e07d6d23221c4b0167676b0` |

The first Fix issue event hashes to
`15adc289b6c9bd4398ba7c7d0cbee38c0849d4c57f47ab5d7597107ec4c66beb`.
Try editing the outcome, removing or swapping records, substituting a
public key or taking a shorter prefix. Each should fail at least one
check above. Match [the external job](https://github.com/frithuz/Bruk/blob/main/examples/audit/ci.json)
to the second file by host, head repository ID and tested commit.
The job is external to both signatures and no deployment is implied.
