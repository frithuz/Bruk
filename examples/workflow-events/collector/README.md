# Verify workflow events with a local Collector

Run this from the repository root on macOS with the [Bruk build prerequisites](../../../README.md),
Python 3.9+ with SQLite 3.30+, and OpenTelemetry Collector Contrib. No hosted
account, Git remote, real agent, cloud credentials or audit enrollment is needed.

## Run the check

The following commands install the tested Apple silicon binary in a temporary
directory. For another architecture, obtain the matching archive and checksum
from the [upstream release](https://github.com/open-telemetry/opentelemetry-collector-releases/releases/tag/v0.138.0).

```sh
set -e
tools=$(mktemp -d)
archive=otelcol-contrib_0.138.0_darwin_arm64.tar.gz
curl -fsSL "https://github.com/open-telemetry/opentelemetry-collector-releases/releases/download/v0.138.0/$archive" -o "$tools/$archive"
echo "7aa1270c6c8914f87d7e93499f10fd360ef583f2164e0a49f270171b16bb274c  $tools/$archive" | shasum -a 256 --check
tar -xzf "$tools/$archive" -C "$tools" otelcol-contrib
python3 -B examples/workflow-events/collector/verify.py --collector "$tools/otelcol-contrib" --build
```

Omit `--build` to reuse a current, verified Bruk Dev package. Omit `--collector`
if `otelcol-contrib` is on PATH. The build uses ad hoc signing. The test copies the
Dev image to a temporary directory, starts a fresh headless desktop with an
isolated home for every case, and accepts only the embedded examples. It starts
the Collector on an ephemeral IPv4 loopback port with separate OTLP JSON file
exporters for Logs, traces and metrics. See [verify.py](verify.py) for the full
configuration. Internal Collector metrics are off.

The script checks real payloads and a separately approved in-memory exporter
module's callbacks. It removes each home and capture directory before running the
[SQLite examples](../queries/README.md) on received batches in memory. A successful
run prints 51 development attempts across three complete captures and six timing
groups for `tests.baseline`. Delete the temporary tools directory when done.

## Cases and expected observations

- **large and small** run the [local artifact cycle](../../artifacts/README.md).
  [The overlay](overlay.json) maps JSON Pointers in that chart to `meta.bruk`
  bindings for the [development declaration](../development.json). Two synthetic
  CPU and memory profiles use 10 cores and 16 GiB with 9 available, or 8 cores
  and 8 GiB with 3 available. Both grant Logs, traces, metrics and reply capture.
- **logs** uses the same chart with only Logs enabled and no machine fields.
  Timing falls back to the observed Log duration. Costs stay unknown.
- **document** checks citations with no files produced. Absent references lead to
  revision and `publishing.quality_checked` with boolean `passed = false`.
  An ordinary agent reply reaches both trace recipients. The scripted agent
  confirms it received the synthetic credential marker. The development run
  checks the private gate answer for its review note. Both markers, the
  declared plan replies, the findings and the test bytes must stay private.
  This case checks actual Mac CPU and installed memory against `sysctl`, OS
  version and build against `sw_vers`, and available memory against surrounding
  `vm_stat` samples with a 1 GiB tolerance. The module receives no machine readings.
- **off, revoke, interrupt and partial** repeat the same decisions. The first
  stops delivery before launch. The second withdraws the Logs grant while paused.
  The third terminates the Collector after its first write. Only the last case
  substitutes a loopback HTTP responder, returning OTLP partial success with
  one rejected record per batch. The app checks the delivery status shown in
  Settings and verifies signed local records separately. Archive delivery stays off.

The development run requests changes, pauses at the second review, edits the
checkout definition, then tears down and remounts the desktop on the same profile.
Resume uses the frozen definition. The exercise checks the Git commit and computes
source, execution, frozen, agent and skill SHA-256 values separately from Bruk.
The isolated worktree's dirty state is unknown at freeze. The last implementation
turn reports a different model from the configured one. The receiver sees one
launch and 26 authored events across 17 attempts, including the failed check
and its retry. Each Log duration runs from the start of its step to the
occurrence. A step span can close slightly later. The timing comparison checks
the SQL groups against the launch configuration and the available memory
ranges at launch and completion.

Each of the six answers follows from the scripted turns and the chosen routes.

| Question | Expected per complete run |
| --- | --- |
| Reviewer outcomes | Correctness has one valid, fixed finding. Style has one invalid, dismissed finding and one finding without a disposition. |
| RED test edits | Two unchanged slices across three baseline visits. The fixture reuses the exact immutable RED input, checked independently by version and digest. |
| Plan revisions | One revision and no planning retries before approval of version two. |
| Costs in micro-USD | Slice one reports 200. Slice two reports 800 plus an estimated 400 for correctness. Unlinked planning reports 2,200. The shared style review has no price or served model. |
| Rework | One coverage omission reopens slice two. The failed check adds one retry. |
| Plan comparisons | Two matches and one deviation. The first pass on slice two omits the separator criterion. |

[checks.py](checks.py) also replays Log and span batches, then separately removes
observations to verify coverage labels. Delta metrics are never replayed. Measured
elapsed times vary. Synthetic hardware labels on one computer test grouping and
cannot establish a performance advantage. The comparisons are scripted workflow
assertions. A changed answer or digest alone cannot establish test edits or drift.

## Troubleshooting and schema changes

- For a stale package, rebuild from this checkout. For a Collector startup failure,
  check the architecture, OTLP HTTP receiver and JSON file exporter support.
  For a memory mismatch retry on a quiet host.
- For missing data, check [the capture and destination grants](../../../man/workflows/events.md#choose-a-recipient-and-review-its-fields)
  and refresh delivery health. A lost acknowledgment can leave delivery uncertain.
  A partial response is final. Recheck the receiver before retrying elsewhere.
- Filter Logs on service `Bruk`, scope `dev.bruk` version `1` and integer
  `bruk.schema_version = 1`. Keep unknown versions separate until a compatible
  loader exists. Keep identifiers and field meanings stable, use a new name
  for an incompatible event and review both grants after a declaration change.
  Missing fields can mean a withheld grant, an unavailable reading or lost data.
- Treat received signals as operational observations. The receiver owns access,
  storage, backup and deletion. Revoking a grant or expiring local files cannot
  recall records already accepted by a backend.
