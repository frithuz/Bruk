**Merge — HOLD** The canary has no assigned observer or halt threshold. Both are required before merge, even with manual promotion. (O5)

Reviewed https://github.com/example/store/pull/17

Base `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` · Head `bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb`

- **Git conflicts** — CLEAR · MERGEABLE
- **Required CI** — CLEAR · UI tests SUCCESS https://github.com/example/store/actions/runs/81
- **Approval** — CLEAR · APPROVED
- **PR status** — CLEAR · OPEN, CLEAN, draft false, 0 unresolved threads
- **Release path** — gated

| Check | Correctness | Integration | Security and data | Operations | Result |
|---|---|---|---|---|---|
| Blast radius | CLEAR C1 | CLEAR I1 | CLEAR S1 | CLEAR O1 | CLEAR C1, I1, S1, O1 |
| Behavioral complexity | CLEAR C2 | CLEAR I2 | CLEAR S2 | CLEAR O2 | CLEAR C2, I2, S2, O2 |
| Potential damage | CLEAR C3 | CLEAR I3 | CLEAR S3 | CLEAR O3 | CLEAR C3, I3, S3, O3 |
| Verification evidence | CLEAR C4 | CLEAR I4 | CLEAR S4 | CLEAR O4 | CLEAR C4, I4, S4, O4 |
| Detectability | CLEAR C5 | CLEAR I5 | CLEAR S5 | HOLD O5 | HOLD C5, I5, S5, O5 |
| Containment and recovery | CLEAR C6 | CLEAR I6 | CLEAR S6 | CLEAR O6 | CLEAR C6, I6, S6, O6 |

## What would change the decision

- **HOLD · O5** — The canary has no owner or halt threshold.
  - **Release manager** — Assign an on-call observer and set a mismatch limit. Evidence needed — A signed one-hour watch plan and a tested alert for a single stale label.

## Evidence and dissent

- Detectability — C5, I5 and S5 cover build checks and access denials. O5 remains HOLD because those signals cannot detect a stale label on a deployed client.

Claim — Rename Ship to Send. Verified — Only the label changes. (ui/send.rs:18)

Must ship together — none identified. Release — gated · A separate manual promotion controls all client delivery. (ops/rings.md:6)

### Correctness

- **C1** — Only opted-in testers see the label initially, then all senders. (ui/send.rs:18)
- **C2** — The same handler runs once on click and retry. (ui/send.rs:21)
- **C3** — A sender could hesitate. Reverting the label restores clarity. (ui/send.rs:18)
- **C4** — UI run 81 passed click, failure and duplicate-click tests. (tests/send.rs:31)
- **C5** — QA checks the rendered text on each build and stops on a mismatch. (tests/send.rs:31)
- **C6** — Disable the beta bundle and restore the previous text. No writes. (ui/loader.rs:55)

### Integration

- **I1** — The desktop cohort goes first. API clients never see this text. (ui/app.rs:74)
- **I2** — No companion PRs. The event name and default binding stay stable. (ui/events.rs:36)
- **I3** — An old client retains the old text until a bundle refresh. (ui/loader.rs:55)
- **I4** — Run 81 covered missing translation fallback and old clients. (tests/i18n.rs:42)
- **I5** — QA compares client snapshots each build and stops on drift. (tests/i18n.rs:42)
- **I6** — Stop promotion and reload the previous compatible bundle. (ui/loader.rs:55)

### Security and data

- **S1** — Both cohorts use the existing signed-in session. (auth/session.rs:23)
- **S2** — The handler still checks the sender role before dispatch. (auth/send.rs:44)
- **S3** — No record or permission changes. A label rollback is sufficient. (auth/send.rs:44)
- **S4** — Run 81 verified denied sends leave state unchanged. (tests/auth.rs:60)
- **S5** — Security watches denials for one hour and halts on any bypass. (ops/access.md:11)
- **S6** — Revoke the bundle. No data migration or state repair is needed. (auth/send.rs:44)

### Operations

- **O1** — The beta ring precedes all desktop users. (ops/rings.md:6)
- **O2** — Only the translation bundle changes. No service ordering constraint. (build/ui.yml:19)
- **O3** — A confusing label affects one screen. The previous bundle is retained. (ops/revert.md:7)
- **O4** — Run 81 verified a failed load selects the old bundle. (tests/bundle.rs:23)
- **O5** — Release engineering checks the signed build before promotion. The canary has no owner or halt threshold. (ops/rings.md:6, ops/canary.md:12)
- **O6** — Freeze the ring, restore the previous bundle and verify client snapshots. (ops/revert.md:7)
