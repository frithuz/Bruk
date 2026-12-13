# Workflow behavior coverage

The numbers below follow the declaration order of the 43 scheduler cases
at the BRUK-399 baseline. They identify behaviors even when a single test
now exercises multiple outcomes. The eight original traces still live in
[workflow_behavior.rs](../workflow_behavior.rs). Their [driver](adapter.rs)
feeds replies to actual pending invocations and advances the virtual clock.

| Cases | Behavior | Current tests |
| --- | --- | --- |
| 1–3 | Sequential outputs, no work, unhandled execution error | [Execution](../../../factory-workflow-runtime/src/execution/tests.rs), [session](../../../factory-workflow-runtime/src/session/tests.rs) |
| 4–8 | Repeat after failure, fixed count, exit conditions, both immediate stops, gate choice | [Wait trace](wait.yaml), [count and approval tests](outcomes.rs), [agent worktree retries](../agent_module_tests.rs) |
| 9 | Review, revise from the note, approve once, exhaust attempts | [Both Fix Issue traces](../workflow_behavior.rs), [isolated PR integration](../agent_module_tests.rs) |
| 10–12 | Exhaustion and recovery, fail or continue, nested handler messages | [Attempt and handler tests](outcomes.rs), [failure trace](handler.yaml), [session recovery](../../../factory-workflow-runtime/src/session/tests.rs) |
| 13 | Retry the original failed operation in its row under a fresh identity | [Retry after restart](../chart/tests.rs), [session recovery](../../../factory-workflow-runtime/src/session/tests.rs) |
| 14–16 | Nearest failure handler, abandon a failed attempt, immediate recovery | [Raw outcome tests](outcomes.rs) |
| 17–19 | Private composite outputs, restore after an edit, restore in a handler | [Child inputs and results](../../../factory-workflow-runtime/src/execution/tests.rs), [frozen chart and held handler](../agent_module_tests.rs) |
| 20–25 | Ordered guards, disjunction, default, continue without a selected case, repeated branches, custom results | [Branch traces](../workflow_behavior.rs), [raw outcome tests](outcomes.rs), [module results](../module_step_tests.rs) |
| 26–31 | Concurrent regions, cancel or wait after failure, first success, stopped workspaces, change summaries | [Parallel traces](../workflow_behavior.rs), [join decisions](../../../factory-workflow-runtime/tests/parallel.rs), [workspace host](../chart_lanes/tests.rs) |
| 32–36 | Hold at the join, run or bypass resolution, reject failed resolution, resume the resolver | [Conflict decisions](../../../factory-workflow-runtime/tests/parallel.rs), [real Git conflicts](../parallel_tests.rs) |
| 37–41 | Agent and gate picks, invalid answers, saved options, merge errors | [Selection and restoration](../../../factory-workflow-runtime/tests/parallel.rs), [agent picker](../agent_module_tests.rs), [checkout failures](../chart_lanes/tests.rs) |
| 42–43 | Nested joins, repeated visits, sibling results surviving a hold | [Nested visits](../../../factory-workflow-runtime/tests/parallel.rs), [hold trace](../workflow_behavior.rs), [buffered completions](../parallel_tests.rs) |

The [parallel executor suite](../parallel_tests.rs) retains all 24 checkout
cases, in order. It covers concurrent starts and slot limits (1–2),
cancellation and waiting (3–5), read-only checks (6), merges into worktrees
and checkouts (7–8), conflicts and resolution (9–14), choosing workspaces
(15–16), stopped and failed copies (17–19), missing Git (20), gates and
holds (21–23), and a sibling retry across a hold (24).

Several assertions reflect the statechart semantics. A nonzero process exit
and a negative gate answer complete their invocations. Their guards choose
the next state. An execution error takes the error path. Held work can
finish into the checkpoint buffer, and an authored reset and timer run only
after resume. Skipped paths have history rows but do not increase the
completion count.
