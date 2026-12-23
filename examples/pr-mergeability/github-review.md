**Merge — HOLD** The canary has no assigned observer or halt threshold. Both are required before merge.

Base `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` · Head `bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb`

**Git conflicts** None · **Required CI** 1/1 passed · **Approvals** Approved

| Check | Result | Conclusion |
|---|---|---|
| Blast radius | CLEAR | Desktop beta testers see the new label first, then all desktop senders. |
| Behavioral complexity | CLEAR | The click handler, retry behavior and permissions stay the same. |
| Potential damage | CLEAR | A confusing label is reversible and changes no stored data. |
| Verification evidence | CLEAR | UI run 81 covered retries, denied sends, fallback and old clients. |
| Detectability | HOLD | Before merge, the release manager must assign an observer, sign a one-hour watch plan and test an alert that stops rollout on one stale label. |
| Containment and recovery | CLEAR | Freeze promotion, restore the previous bundle and verify client snapshots. |
