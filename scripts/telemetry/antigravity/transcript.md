# Optional Antigravity response detail

Enable **Antigravity response usage from local transcripts** for capture
and for the trace destination. Both permissions start off. The reader
supports only managed Antigravity 1.5.30 on Apple silicon macOS. It
does not install hooks, change sandbox rules or enable native collection.

An approved host reads the current session's private transcript on a
background worker. It checks the history on resume, requires a new user
turn, validates ACP message steps and compares all usage counters with
ACP before delivery. Missing, ambiguous or changed history can leave
a reply with no breakdown. The reader rejects links, partial lines,
unexpected rows and files over 8 MiB. Revoking access stops further
reads and delivery.

Each supplemental `agent.usage` record has source `transcript` and
contains only numeric usage events as detail. Output includes any
reasoning. For example, two events with 120 and 232 tokens include
30 and 44 cache reads respectively. The ACP report counts the 352 once
and identifies 15 thought tokens across the turn. Keep per-response
reasoning, model identity, request timing, retries, titles and cost
unknown. The event timestamp records observation time.

## Verification

Run `pnpm exec cargo nextest run --locked -p factory-modules --lib session::transcript`.
The tests replay the [BRUK-552 comparison](https://plan.frithuz.dev/api/attachments/0d0815c1-7fd3-4860-a72b-be45a2e66cc4/raw)
with synthetic content in place of private fields and recover 18 completed
responses from 16 sessions. The 16 background requests are absent.
A failed follow-up retains only the known 120 tokens as incomplete.

We repeated the [managed smoke setup](managed.md) with a recording
destination and both permissions enabled. Baseline and read-only replies
each produced one response, the lead and helper produced three and one,
and parallel and reopened chats each produced two separately attributed
responses. Both command exit codes yielded 120 and 232. The failed
follow-up yielded a partial 120. Disabled capture emitted nothing.
