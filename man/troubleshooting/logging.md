# System logging

In Console on your Mac, filter by the subsystem `dev.frithuz.bruk` for Bruk or
`dev.frithuz.bruk.dev` for [Bruk Dev](../about/bruk-dev.md). Use the same substitution
in the Terminal commands below. Choose a category to narrow the search.

| To investigate | Categories |
|---|---|
| Launch, the Bruk folder, the database or updates | `boot`, `storage`, `app` |
| Projects, settings and credentials | `projects`, `preferences`, `secrets` |
| Chats, agent sessions, permissions and tools | `chat`, `modules`, `mcp` |
| Workflow runs, issue intake and notifications | `workflow`, `work_queue`, `inbox` |
| Warnings or errors from libraries Bruk uses | `runtime` |

The `system_log.init` line gives the Bruk and macOS versions, CPU architecture, build,
enabled features and how Bruk found its folder. Bruk records panics at fault level. Each
line is limited to about 960 bytes. Project names, host names, file paths and identifiers
can appear in the log. Review a recording before sharing it.

You can also use Terminal.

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

## Checking a launch

If a project opens with default settings, look for `db.load_project_settings_failed`.
Bruk protects the saved settings by blocking writes to that project's settings until
you reopen Bruk. If Bruk can't read the run list, it skips cleanup to preserve folders
that a held run might still need. Look for `sweep=skipped` in `storage`.

## Following a chat

Find `chat.turn.start` and search for its `chat_id` across categories. The
`session.opened` line connects the chat to Bruk's `session_key` and the agent's
`session_id`. Use the key to follow permission prompts and MCP connections even if the
same agent is answering another chat. A `chat.turn.gave_up` warning means Bruk stopped
waiting for the agent. The reason and wait time distinguish a stop, a quiet agent and a
lost sign-in.

## Measuring durations

Record Bruk with the Logging template in Instruments and open the os_signpost intervals.
Look for `workflow.run` and `workflow.step` in `workflow`, `chat.turn` in `chat` and
`agent.start` in `modules`. The start message identifies the run, step, chat or module.
A turn that reuses a running agent may have no startup interval.

## Following a workflow run

Start the stream before launching the run. Filter by `run_id` to follow it across restarts.
The default stream includes step starts, failures, branch and retry decisions, interruptions
and recovery. A step can fail even when a handler lets the run succeed.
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
