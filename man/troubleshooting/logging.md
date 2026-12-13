# System logging

Bruk writes structured diagnostics to macOS Unified Logging (`os_log`) under subsystem
`dev.frithuz.bruk`, grouped by category (`boot`, `app`, `storage`, `projects`, `providers`,
`chat`, `workflow`, `mcp`, `secrets`, `github`, `work_queue`, `inbox`, `machines`,
`preferences`, `modules`, `runtime`), and the phases of each launch to Instruments
(`os_signpost`) under `boot`. The module host and what modules log go to `modules`, and the
warnings and errors of the libraries Bruk uses to `runtime`. Each record is one line, cut off
after about 960 bytes. Panics are recorded at `fault` level so `.app` crashes leave a trace in
Console.app. Secret values and raw credentials are never logged.

```sh
# Stream live operational logs across all categories
log stream --predicate 'subsystem == "dev.frithuz.bruk"'

# Include verbose debug and trace records
log stream --info --debug --predicate 'subsystem == "dev.frithuz.bruk"'

# Focus on specific categories
log stream --predicate 'subsystem == "dev.frithuz.bruk" && category IN {"workflow", "chat", "secrets"}'

# Inspect recent logs or errors from the last 10 minutes
log show --predicate 'subsystem == "dev.frithuz.bruk"' --last 10m
log show --predicate 'subsystem == "dev.frithuz.bruk" && messageType >= error' --last 10m
```

## Following a workflow run

Start the stream before launching the run. Filter by `run_id` to follow it across restarts.
The default stream includes launch, end, interruption and recovery decisions.
Add `--info` for dispatch, outcomes, stale attempts and verification, and `--debug` for
states, selected transitions, timers and checkpoint revisions.

```sh
log stream --info --debug --predicate 'subsystem == "dev.frithuz.bruk" AND category == "workflow" AND eventMessage CONTAINS "workflow.machine."'
```

1. Find `launch` and the initial `state`. A `pending` entry identifies a request by path,
   invocation and attempt. A composite starts another scope beneath the caller. Parallel
   paths can interleave.
2. Match `dispatch` to the saved revision and operation ID. A pending request alone doesn't
   establish that Bruk dispatched work. Match `outcome` to the attempt. A nonzero exit
   can still be a completed outcome.
3. In `transition`, follow `trigger`, the selected YAML location in `edge` and the targets in
   `to`. A timer can trigger another visit to the same state with a new attempt. A withdrawn
   attempt can produce a late result marked `stale`. Bruk ignores it.
4. Check `end` for the phase, reason and hold. After an interruption, `recovery_review` and
   `verification` report checks without dispatching work. An unknown result requires an
   [operator decision](../workflows/held-runs.md#checking-interrupted-work). Look for
   `retry_confirmed`, `recovery_continued` or `recovery_stopped`.

These records use identifiers and result categories. For the command, prompt, gate note or
full error, use the step transcript. Keep sensitive text out of state and invocation names.
