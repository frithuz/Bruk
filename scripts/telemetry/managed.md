# Organization-managed traces

**Claude Code and Codex enterprise trace parentage is unverified.**
[BRUK-608](https://plan.frithuz.dev/garbee/issue/BRUK-608) was canceled
because no managed enterprise environment was available. Neither provider
has demonstrated a combined Bruk and provider trace under enforced policy.
Use the checklist below when a managed setup becomes available.

The local runs on Apple silicon macOS used synthetic turns and loopback
receivers. Here, a Bruk-managed launch means Bruk started the adapter.
It says nothing about organization policy.

| Provider | Local build tested | Local evidence | Forced policy | Disabled policy |
| --- | --- | --- | --- | --- |
| Claude Code | claude-agent-acp 0.117.1, SDK 0.3.341, Claude Code 2.1.341 | [SDK query parent](claude/README.md) | Unverified | Unverified |
| Codex | Node 26.15.0, codex-acp 2.14.1, Codex 0.177.4 and Node 26.15.1, codex-acp 2.16.1, Codex 0.178.0 | [App-server launch parent](codex/README.md) | Unverified | Unverified |

Bruk can send its own approved spans to a separate destination. The
provider controls telemetry sent directly to its organization. Bruk
cannot filter or revoke that traffic. Codex has a single native trace
route. Any copy requires organization-approved routing at the collector.

## Verification checklist

Use only a disposable tenant and synthetic turns authorized by its
administrator. Repeat each check for each provider and each policy.

1. Record the Bruk commit, OS, architecture, adapter and runtime builds,
   account mode, enforced policy revision, sampling decisions and
   destination aliases. Keep the enforced endpoint, headers and TLS
   settings intact. Obtain separate credentials for Bruk's approved
   destination.
2. Have the administrator provide forced and disabled tracing profiles.
   Compare effective policy before and after a turn. Check collector
   access records for the expected client identities, an empty competing
   receiver and zero credential crossover. Verify Bruk can still deliver
   its permitted records independently when native tracing is disabled.
3. Where propagation is allowed, sample both streams in the same backend
   and tenant. Walk from an observed model request through every parent
   to the Bruk turn. Check equality of the trace ID throughout and match
   every child parent ID to the actual parent span ID. A matching time,
   model or session name alone cannot establish ancestry.
4. Repeat with sampling off for each stream, separated tenants and
   stripped context, using only controls the administrator permits.
   Record which spans remain visible, any missing parent and the
   independent Bruk outcome. Report a combined tree only for a verified
   path. Leave unsupported combinations unverified.
5. Record a redacted hierarchy and fallback for each provider in the
   test report. Use consistent aliases for IDs after checking the original
   values in the tenant. Include receipt counts for both streams and
   the competing receiver. Omit raw captures, prompts, endpoint URLs,
   tenant names, headers, keys and certificate material. Update the
   manual's provider matrix only for the verified combinations.
