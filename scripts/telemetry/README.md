# Verifying OpenTelemetry

For workflow Logs and cross-run comparisons, run the
[receiver-side SQLite examples](../../examples/workflow-events/queries/README.md)
on synthetic records or the Collector's OTLP JSON Lines.

For the [user guide](../../man/costs/opentelemetry.md), start with
Settings › Advanced. For a disposable desktop check, build on macOS
with the Dev channel and the checkout's pinned dependencies installed.

```sh
pnpm test:self-host --build --telemetry
pnpm test:self-host --trace-links
pnpm exec cargo nextest run --locked -p factory-modules --no-default-features --lib telemetry::
pnpm exec cargo nextest run --locked -p factory-runner --test subagents a_recovered_workflow
pnpm exec cargo nextest run --locked -p factory-store --test telemetry_usage
```

The first command builds or replaces the local Dev output. The launcher
checks its receipt and signature, copies the app, clears the environment
and creates a fresh Dev session with memory credentials for each case.
Use `--telemetry` alone to reuse an up-to-date package. Pass `--timeout`
with a positive number of seconds to change the 90-second deadline for
each desktop. No external provider or Langfuse service is needed.
The trace-link command separately uses local acknowledgements and intercepts
URL opens in the test window. It can run alongside `--modules`.

## What each check establishes

The packaged test mounts the actual desktop on a headless Native Shell
engine. It opens the OpenTelemetry editor, applies settings through the
host, launches a Git workflow and clicks Approve or Stop. A shell
command exits 7 the first time and succeeds on retry. Two lanes run in
parallel. A scripted provider supplies two turns of one conversation
through the chat executor. Each reports 100 input and 20 output tokens.
Only the reopened turn reports a cost, an estimate of 12,345 micro-USD.

The independent [relay](../../examples/native-module/relay/README.md)
runs as its own SDK process. The approved test package uses a fixed
loopback stdio bridge to that process. Bruk never executes a path read
from the launcher. The separate `live_native` suite installs the real
ZIP and checks trust withdrawal and reinstallation.

The [Rust checks](../../crates/factory-bundle/src/telemetry.rs)
compare trace IDs, parent IDs, operation names,
outcomes and token totals across receivers. It checks that only the trace
endpoint receives the synthetic header and that keys, prompts, output
and vendor fields stay out of both payloads. The slow, offline, HTTP 401
and HTTP 429 cases check run completion and a bounded quit. A slow
destination can lose queued records at quit. Stopping an exporter cannot
recall an HTTP request already in transit.

The last JSON line contains all fourteen case names. The six active routing
cases report direct and relay span counts and a token total. Disabled routes,
outages, cancellation, reset and key rotation report request counts. A failed
case names the scenario and exits with an error before printing the summary.

The runner test exercises recovery separately. It interrupts at a gate,
saves an approved checkpoint to disk, starts a fresh host and restores
the run. Two agents with different model settings use a fake Claude ACP
peer and the real MCP relay. A one-child limit queues the second helper.
A tool fails. After recovery a shell retry succeeds and the shipped
OpenRouter step uses an HTTP fixture. Every recorded span's ID, parent
and timestamps must match the wire capture. The one logical run accounts
for 1,050 lead tokens, three reports of 110 and one generation of 17,
or **1,397 tokens** and **123 micro-USD** in reported charges. This is
a host restart at a durable checkpoint. The packaged UI check does not
simulate killing a Mac app during a remote call.

The [accounting fixtures](usage.md) reconcile the local SQLite Dashboard,
chat logs and separate trace and metric grants. The three providers each
count 240 tokens on a tool turn and 480 for lead plus helper. Antigravity
also covers 120 + 232 in separate responses and an interrupted follow-up
with only 120 known tokens. Native request detail never adds another charge.

## Provider evidence and limits

- [Claude Code](claude/README.md) and [Codex](codex/README.md) use
  Bruk-managed launches with synthetic HTTP peers and verified build
  identities. Their checks walk recorded parents, including separate
  helpers and titles. Cancellation can leave an unfinished request.
- [Antigravity](antigravity/README.md) keeps host coverage. The tested
  adapter exported no native traces. A Stop hook cannot reliably
  establish the result. Transcript usage requires independent consent.
- [Organization-managed export](managed.md) remains unverified. Local
  captures cannot establish sampling, policy or same-tenant joins.
  Live billing, other builds and untested account modes remain unknown.
- [Langfuse](langfuse/README.md) has its own optional viewer checks.
  The core build and receiver checks above run independently of them.

## Recorded desktop check

On 14 December 2026 the ad hoc signed Bruk Dev app passed channel and
signature checks on arm64 macOS 27.3. All 14 core cases passed in 16.9 s.
The module list at startup contained only the offline fixture. The app
used separate trace and metric endpoints. The relay received one
combined stream on its own endpoint. These are counts from this run.
Revocation counts can vary with batching.

| Case | Direct spans | Relay spans | Accounted tokens |
| --- | ---: | ---: | --- |
| No destinations | 0 | 0 | 240 local |
| Direct only | 27 | 0 | 240 direct |
| Relay only | 0 | 27 | 240 relay |
| Both | 27 | 27 | 240 each |
| Withhold chats from relay | 27 | 19 | 240 direct, zero relay |
| Stop relay at approval | 27 | 9 | 240 direct |
| Stop direct at approval | 9 | 27 | 240 relay |

In the parallel capture the two chat roots shared an opaque session
identifier. Selected rows below show the first ten hexadecimal digits
of synthetic IDs. The checker compared full IDs. The shell retry
succeeded under a separate attempt of the original execution.

| Trace | Span | Parent | Operation | Outcome |
| --- | --- | --- | --- | --- |
| 2b35fa02f1 | 6b8e516817 | — | workflow.run | success |
| 2b35fa02f1 | cdaa68d5d7 | 6b8e516817 | workflow.execute | success |
| 2b35fa02f1 | e1afccfc64 | cdaa68d5d7 | workflow.step | failure |
| 2b35fa02f1 | f5da3b7f81 | e1afccfc64 | workflow.shell | failure |
| 2b35fa02f1 | d5586c87c9 | cdaa68d5d7 | workflow.step | success |
| 2b35fa02f1 | c94488e4ad | d5586c87c9 | workflow.shell | success |
| a968f456da | 158a7d776c | — | chat.turn | success |
| a968f456da | 797e23397d | 158a7d776c | agent.turn | success |
| e276bc39f0 | d771952100 | — | chat.turn | success |
| e276bc39f0 | 29570ecedf | d771952100 | agent.turn | success |

A separate stopped workflow ended as cancelled. Reset cut off subsequent
delivery. Key rotation left earlier in-flight work behind. The 401 case
never retried the same span, the 429 case retried the same IDs, and the
slow and offline receivers left the run successful. The telemetry shutdown
check stayed below one second. The combined module lifecycle and intercepted
viewer-link smoke test also passed.

Two early debug checks under compiler load observed incomplete batches
at quit. The Dev test now waits for healthy delivery between chat turns,
and still quits with requests outstanding in the outage cases. The
production worker retains its shared 300 ms drain deadline. The newer
Stop and Reset race guard, delivery-age display, manual and test
synchronization were checked in the rebuilt debug desktop and workspace
tests after the optimized package build began.
