# Claude Code request traces

Enable native capture in both the profile and a trace destination. In a
local API-key session, the host can observe a managed query on Apple
silicon macOS with the verified 0.117.1 adapter, embedded SDK 0.3.341
and Claude Code 2.1.341. Bruk checks both executable hashes before
requesting a receiver. A disposable private profile with no login marker
also supports synthetic testing. Other accounts, unverified builds,
observed managed policy or unsafe settings keep host-only coverage.

Each new or resumed query gets its own parent. Approval and execution
remain under the native tool. A retry may share a request span with the
first attempt. Automatic titles are separate. Usage events on these
observations explain individual requests. [Only the ACP turn counts
toward usage](../usage.md).

Bruk pins the process environment and the SDK's session settings. Trace
delivery uses a temporary loopback HTTP/JSON endpoint with no external
credentials. Native log, metric and detailed content flags are disabled.
A command or MCP tool can still see the opaque W3C launch context. Do
not put private information there. No organization-managed route has
been verified. Native delivery is best effort during the bounded drain.

## Verification

Run `pnpm exec cargo nextest run --locked -p factory-module-claude --lib` and
`pnpm exec cargo nextest run --locked -p factory-modules --lib telemetry::native`.
The [BRUK-550 capture](https://plan.frithuz.dev/api/attachments/2a89c012-9f6c-452e-bb33-5383ee691a9f/raw)
projection retains the parent edges, operation names and status fields
from 108 spans in 33 cases. Of these, 99 reached the expected parent.
The unpinned repository and prompt-only controls accounted for the nine
unmatched spans. The tests restore the OTLP envelope and
check reachability, delayed titles, repeated interactions and rejected
parents. They require no provider or network beyond loopback.

We also adapted the [BRUK-550 kit](https://plan.frithuz.dev/api/attachments/a41c0fe9-86bb-44c9-9113-a8509b636a6f/raw)
in a disposable checkout based on `4ba24e9`. We verified the archive and
both executable digests from that kit. We used a fresh isolated profile,
a synthetic key and a loopback Messages server. The harness injected
only synthetic model configuration and local network controls. The real
host supplied each native parent and receiver. No user settings changed.

| Managed case | Observation |
| --- | --- |
| Disabled | Host spans only, 120 tokens |
| Project and trusted repository conflicts | Correct ancestry and launch tag, no competing delivery |
| Parallel chats and reopen | Independent parents. Both reopened turns contributed 1,392 micro-USD each |
| Lead and helper | Three main requests under the lead, one under the helper, 360 + 120 tokens |
| Workflow with a command | Two main requests, one title, 240 ACP tokens |
| Command exit 7 | Failed native execution, successful chat, 240 tokens |
| Served model mismatch | Native response and ACP usage reported Sonnet while the request named Opus |
| 503 then recovery | One main request span with attempt 2 |
| HTTP 400 | Failed ACP turn and failed native request |
| Cancellation | Stopped chat without a completed main request |
| Four-second destination delay | Chat finished with 120 tokens before the receiver acknowledged delivery |

An early concurrent run lost batches. On this macOS host accepted sockets
inherited nonblocking mode. The host now restores blocking reads with the
existing deadline and tests split frames. Repeated concurrent runs showed
both parent trees. Preserve local usage and outcomes even when no native
batch arrives.
