# Export and verify workflow files offline

Use an inventory to share checksums, or include the original files so a recipient can
open them after you remove the project. Neither option requires an account, telemetry,
a module or [signed audit delivery](audit-delivery.md).

## Choose exact versions

1. In [Run history](README.md#a-projects-run-history), open a step or review with
   **Local files**. Choose **Export versions…**. The same action is available in an
   Inbox review.
2. Select versions from this project. The current run appears first. Use the run
   number, producer, attempt and version ID to distinguish identical names. For the
   [local example](reviewing-artifacts.md), select the approved **plan · v2** and
   both **report** versions.
3. Leave **Include original files** off for an inventory. Turn it on to copy the
   eligible files. Choose **Preview package**. Check the file count, total bytes
   of selected contents, omissions and checksums. Open **Manifest record** to see
   the exact fields for one version. **Preview text** shows a
   limited local view. Use **Change selection** to exclude a version completely.
4. Click **Choose folder…**, then **Export here**. Bruk creates a new
   `bruk-artifacts-…` folder. It rechecks each copy against the selected version.
   If a file expires or disappears, its record remains and the saved file count
   can be lower than the preview. **Cancel** stops an export in progress.

Only selected versions appear in the manifest. Run transcripts, commands,
review notes, costs, machine details and credential records stay out. The
references and digests still let recipients link versions across packages.
Original files can include private information, including a declared agent reply.
Bruk omits files that match known secrets at capture or export. Checks can miss
short, encoded or unfamiliar credentials and files saved before these checks
were added. Inspect the complete files, including binary data, before sharing.

## Verify a package

Treat every export as data. Never run anything from the export folder, including
the `verify.py` file in older packages. New packages contain only the manifest,
a completion marker and any included original files.

On a Mac with Bruk installed, open Terminal and run `Bruk verify <folder>`.
Pass the export folder as an argument. The command works offline and opens no
window or profile.

```sh
/Applications/Bruk.app/Contents/MacOS/Bruk verify "/path/to/bruk-artifacts-example"
```

Both the app and the standalone verifier check `manifest.jsonl` against `COMPLETE`,
check the size and SHA-256 of every included original and list omissions. A
missing or changed file, an unexpected file or a link fails verification with a
nonzero exit status. Discard a folder with `INCOMPLETE` or without a valid
`COMPLETE` marker. After an interruption or a full disk, select a writable folder
with sufficient space and export again. Copies you save outside Bruk survive
project removal and [local cleanup](README.md#keeping-local-artifacts).

### Verify without installing Bruk

The standalone command is `bruk-verify <folder>`. Before going offline, get
the verifier from a trusted
[Bruk release](https://github.com/frithuz/Bruk/releases), independently of the
person sending the export. Choose the executable for your computer and its matching
`.sha256` file. Replace `v1.2.3` in these examples with the full release tag,
including the initial `v`.

| Computer | Download |
| --- | --- |
| Mac with Apple silicon | `bruk-verify-v1.2.3-macos-arm64` |
| Linux on x86-64 | `bruk-verify-v1.2.3-linux-x86_64` |
| Linux on ARM64 | `bruk-verify-v1.2.3-linux-arm64` |

Transfer both files to a separate, trusted tools folder on the receiving computer.
Keep their original names. From that tools folder, check the downloaded program.
For example, on macOS run

```sh
tool=bruk-verify-v1.2.3-macos-arm64
shasum -a 256 -c "$tool.sha256"
```

On Linux, set `tool` to the Linux filename and run `sha256sum -c "$tool.sha256"`.
Proceed only if the check reports `OK` for that exact filename. This checks
the transfer. Anyone who can replace both files can supply a matching
checksum. Stay in the tools folder and make the verified file executable.

```sh
chmod u+x "$tool"
```

On a Mac, run `./"$tool" --help` on that Mac **before disconnecting** so
macOS can retrieve the notarization ticket. Once offline, check the export.

```sh
./"$tool" "/path/to/bruk-artifacts-example"
```

### Match an approved version

To check an approval, first [verify the signed evidence](audit-format.md#verify-coverage-and-signatures)
with your organization's trusted keys. Find the exact `gate.answer` with
`decision_kind` set to `approval` and `choice` set to `approve`. Copy one
[file reference](audit-format.md#match-a-file-to-a-signed-event) such as
`artifact_review_1` from that evidence. Use its value in place of the example
below. Add `--reference` to either verification command, as shown here with
the installed app.

```sh
reference="original:44cd73af-caa6-46e0-940e-233f15401c17:sha256:3301a407c2dd1665ce10293387c8f609497a7d23deeb8ad1655e930aee57cc43"
/Applications/Bruk.app/Contents/MacOS/Bruk verify "/path/to/bruk-artifacts-example" --reference "$reference"
```

The verifier requires an included original with both the expected version
ID and SHA-256 digest. A missing, omitted, expired or transformed copy
cannot pass this check. A match establishes that the bytes agree with
the reference. The verifier cannot authenticate a signature, identify a
reviewer, or show whether they read the file.

## Read the manifest

Each line of `manifest.jsonl` is one JSON object with `manifest_version` 1.
`project_ref`, `run_ref`, `producer_ref`, `attempt_ref` and `output_ref`
identify the project in this profile, run, producing step, visit and output.
`version_id` identifies the original version. `review_refs` lists answered
review occurrences pinned to that version. An empty list means no such
reference was recorded. The manifest omits answers and original filenames.

`media_type` is the declared type, withheld for sensitive matches.
`schema_version` is null if no schema version was recorded.
`byte_count` and `sha256` describe the original even when its bytes are absent.

| `availability` | Meaning |
| --- | --- |
| `exported` | `file` names a verified `<version_id>.bin` copy. Its `representation` is `original`. |
| `omitted` | The inventory excludes contents or a sensitive match prevented a copy. |
| `expired` | Local retention retired the bytes. |
| `unavailable` | Bruk could not read or verify this version. |

To compare with a module delivery, match the package's `version_id`,
`byte_count` and `sha256` to the archive's inventory. A delivery ID identifies
a send to one destination. A version ID identifies the file across exports.
For a [Langfuse S3 archive](../costs/langfuse.md#publish-artifacts-to-s3),
check the manifest's `artifact` fields and require `verified` coverage before
using the object. The [local exporter example](../../examples/native-module/archive/README.md)
checks both destinations against the same package.

Only originals are included. For all omissions, `file` and `representation`
are null. A checksum match shows that bytes agree with the manifest. Anyone
able to replace the package can replace its checksums too. Use independent
[audit evidence](audit-evidence.md) to match a file to a recorded approval
and check the account attribution.
