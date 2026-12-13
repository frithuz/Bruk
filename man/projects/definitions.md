# Definitions

A project keeps its own agents, skills, workflows and composites in its repository, under
`.agents/bruk/`. Bruk reads them from the project's checkout, together with its built-in ones,
those of the modules that are on (see [Definitions](../modules/definitions.md) in the module guide)
and those of the definition packs `bruk.yaml` brings in. The repository's own win, then the
packs', then the modules', then Bruk's built-in ones: an id means the first of those that has it,
and `<namespace>/<id>` reaches another one's (`builtin/reviewer`).

```text
.agents/bruk/
├── bruk.yaml             Definition packs
├── agents/<id>.md        Agents: Markdown with YAML frontmatter
├── skills/<id>.md        Skills, or skills/<id>/SKILL.md
├── workflows/<id>.yaml   Workflows (.yaml or .yml)
└── composites/<id>.yaml  Composites: steps a workflow runs as one (.yaml or .yml)
```

Ids are lowercase letters, digits, `-` and `_`. Every workflow and composite file has `id:` and
`name:`, or it doesn't load. An agent or skill file without `id:` takes the file's name (a skill in
`skills/<id>/SKILL.md` takes its folder's), and one without `name:` reads its id capitalised
(`test-writer` reads Test Writer). A workflow or composite file with a key Bruk doesn't read
doesn't load; an agent file with one loads, and Validate and Bruk's
[system log](../troubleshooting/logging.md) warn about the key, since other tools read these files
too. A skill file's other keys do nothing. Validate in the workflow editor reports what's wrong
with a workflow and with the agents, skills and composites its steps use, those inside its
composites included: an agent's skills that no definition has, its `extends` that would change
what its base sets, the keys in its file Bruk doesn't read, and what's wrong with a composite's
steps. It also warns when an intake sends issues or pull requests to a workflow
that can't accept them (see [Inputs](#inputs)).

A file that doesn't load (a missing `id:` or `name:`, a key Bruk doesn't read, a value that
doesn't parse) is left out, and Bruk says which and why. The Workflows page shows a banner, **Didn't
load**, that lists each such file with the reason, along with a `bruk.yaml` or a definition pack
that doesn't load (see [bruk.yaml](#brukyaml)); press **Reload** once it's fixed. Project
Settings › Workflows lists the workflow and composite files among Discovered workflows as **Not
loaded**, with the reason, and a `bruk.yaml`, definition pack or module's definitions that don't
load too, since they take their workflows with them. Validate reports a file that a workflow's
steps would use: an issue when nothing else has its id, and a warning when another layer's
definition with that id is used instead (Bruk's own `reviewer` when the project's `reviewer.md`
doesn't load, say). Of two workflow files in one folder with the same id, only the one whose name
sorts last loads, and the other is listed as not loaded.

## Agents

An agent's frontmatter says how it runs, and the text after it is its instructions.

```markdown
---
name: Reviewer
description: Reviews the diff for bugs and missing tests.
sandbox: read_only
skills: [test-verification]
tools:
  deny: ["Bash(git push:*)"]
---
Review the change. Report what's wrong, most serious first.
```

| Key | What it says |
| --- | --- |
| `id` | Its id, when it isn't the file's name. |
| `name` | Its name as Bruk shows it; else its id, capitalised. |
| `description` | What it's for. An agent that can start it as a subagent reads this. |
| `extends` | The agent it builds on (see below). |
| `provider` | The agent it runs on (`claude`, `codex`, `antigravity` or another module's), unless its step or chat names one. A step with neither runs on the project's **Default provider** (Project Settings › Providers). |
| `model` | The model it asks for, unless its step or chat names one. A step with neither asks for the project's **Model override**, when there is one. |
| `reasoning_effort` | Its effort, or the nearest its agent offers (see [Models and effort](../agents/README.md#models-and-effort)). |
| `sandbox` | `read_only`, `workspace_write` or `full_access`; else the project's mode. A chat's access goes over it. |
| `tools.allow`, `tools.deny` | The tools it may and may not use, in Claude's names and rule syntax (`Bash(git log:*)`, `mcp__linear`), meaning what they do to Claude: `Edit` covers `Write` and `NotebookEdit` too (see [Tool lists](../agents/README.md#tool-lists)). |
| `skills` | The skills whose instructions it gets after its own. |
| `subagents` | The agents it can hand work to (see [Subagents](../agents/subagents.md)). |
| `include_repo_instructions` | `false` leaves out the repository's own settings, hooks and instructions, which its sessions load otherwise: on Claude the `.claude` settings, hooks, skills, commands and `CLAUDE.md`; on Codex the `.codex` config's hooks and `AGENTS.override.md` (else `AGENTS.md`), though the rest of that config and its rules still load; on Antigravity the hooks, customization folders, `AGENTS.md` and `GEMINI.md` (see [What an agent sees](../agents/README.md#what-an-agent-sees)). |
| `mcp` | The MCP servers it needs; it then gets only those (see [MCP servers](../agents/mcp-servers.md)). |

`extends` only adds to the agent it names: its instructions come after the base's, and its lists
(`skills`, `subagents`, `tools` and `mcp`) add to the base's. Its `provider`, `model`,
`reasoning_effort`, `sandbox` and `include_repo_instructions` fill in only what the base leaves
unset: one that would change what the base sets keeps the base's, and Validate warns about it for
each step that uses the agent. Its own `name` stands, and its `description` unless it has none. An
agent that extends its own id builds on the one it overrides, so a project's `reviewer` with
`extends: reviewer` builds on Bruk's.

## Skills

A skill is instructions an agent or step gets on top of its own: a Markdown file with `id`, `name`
and `description` in its frontmatter and the instructions after it. Only the skills an agent's or a
step's `skills:` names reach it, after the agent's own instructions. A step whose agent or own
`skills:` names a skill no definition has fails, and so does one whose agent declares a subagent
whose `skills:` does (Validate reports one the step or one of its agent's subagents names).

## Workflows

```yaml
id: review
name: Review
description: Reviews a change.
inputs:
  prompt:
    required: true
    description: What to review.
max_concurrent_subagents: 2
steps:
  - kind: agent_task
    id: review
    name: Review the change
    agent: reviewer
    prompt: Review {{ inputs.prompt }}
```

| Key | What it says |
| --- | --- |
| `id`, `name` | Its id and its name; every workflow file has both. |
| `description` | What it does. |
| `draft` | `true` makes it a draft: marked Draft on the Workflows page, under its Drafts filter, and with its switch in Project Settings › Workflows off until turned on, so it starts no run. |
| `inputs` | What a run of it is given, by name (see [Inputs](#inputs)). |
| `max_concurrent_subagents` | How many [subagents](../agents/subagents.md) each of its agent steps runs at once, over Project Settings' and Settings'. A whole number of at least 1, or the file doesn't load; more than 16 runs 16. |
| `max_parallel_steps` | How many of its steps run at once in [parallel blocks](#parallel-blocks), over Project Settings' and Settings'. A whole number from 1 to 16, or the file doesn't load. |
| `steps` | Its steps, in order (see [Steps](#steps)). A file with `nodes:`, the key before, doesn't load: rename it to `steps:`. |

A file that still has `triggers:` loads, and Validate warns that it does nothing; saving the
workflow in the editor leaves it out.

### Inputs

Select **Inputs** at the top of the workflow editor, choose **+ Add input**, give it a name
and choose **Text**, **Issue** or **Pull request**. Check **Required** if a run needs a value.
Save the workflow before opening **Run…**. In the workflow file, each entry under `inputs`
can also have a `description` and a `default`.

- `string` is the default type. **Run…** shows a text box with the default filled in.
- `issue` lets you pick an issue from the Work Queue.
- `pull_request` lets you pick a pull request from the Work Queue. Bruk requires an isolated
  checkout before it can start a pull request run.

This example passes the source and target branches to a shell step.

```yaml
id: show-branches
name: Show branches
inputs:
  patch:
    type: pull_request
    required: true
    description: Choose a pull request to inspect.
steps:
  - kind: shell_command
    id: branches
    name: Show branches
    env:
      HEAD_BRANCH: "{{ inputs.patch.branch }}"
      BASE_BRANCH: "{{ inputs.patch.base }}"
    command: 'printf "%s -> %s\n" "$HEAD_BRANCH" "$BASE_BRANCH"'
```

For either kind of work, `{{ inputs.patch }}` gives an agent the task description with the
title and body quoted as JSON strings. Substitute your input's name for `patch`.
Use `.number` for the number, `.key` for the display key (such as `#12` or `MKT-12`),
`.title` for the title on one line and `.body` for the quoted body. A pull request also gives
you `.url`, `.branch` and `.base`. Pass these values to shell commands through `env` as above.
**Validate** reports unknown inputs and fields, which would otherwise read as empty.

**Start** waits for every required input without a default. [Intake](issues.md#intake)
fills the first input of the matching type in alphabetical order by name. Every other input
must be optional or have a default. This applies even to a second input of the same type.

`{{ inputs.run.title }}` gives the run title, such as `Pull request #48: Fix retries` or
`Issue MKT-12: Fix retries`. A pull request takes precedence over an issue. Without either,
the title is the workflow's name.

A workflow switched off in Project Settings › Workflows starts no run, by Run… or by intake;
runs already going finish.

### Steps

Each step has a `kind`, an `id` (lowercase letters, digits, `-` and `_`) and a `name`. No two of a
workflow's steps have the same id, its loops and the steps inside them included, and no two of a
composite's do (a composite's steps can share ids with the workflow's, as they're its own):
Validate reports two that do, and Bruk doesn't run the workflow. A prompt, body or title can
bring in `{{ inputs.<name> }}` and what an earlier step gave:
`{{ steps.<id>.output }}`, and `.stdout`, `.stderr` and `.exit_code`. A `composite` step gives
its composite's `outputs` instead (see [Composites](#composites)), a `module_step` also the
outputs its type declares, an `approval_gate` also `choice` (see [Approval gates](#approval-gates)),
a `branch` only `case` (see [Branches](#branches)), a `parallel` block `status`, `lanes`,
`conflicts` and `conflicts.files`, and `picked` under `join: pick` (see
[Parallel blocks](#parallel-blocks)), and a `loop` or
`set_issue_status` step gives nothing. An expression
that names nothing becomes empty, and Validate warns about a `steps.<id>.<name>` that names no
step the workflow runs itself (one inside a composite doesn't count) or an output that step
doesn't give, such as a misspelt `steps.plan.ouput`. It also warns about one whose step doesn't
always run before the step that reads it, which may get nothing: a later step, a later step of the
loop both are in (the previous attempt's is `{{ loop.previous.<id>.<name> }}`), or an
`on_failure:` step, which runs only once what it handles fails. And it warns about one read after a
step or block whose `on_failure:` goes on with `then: continue`, which may have failed and given
nothing (its own `on_failure:` steps read it without a warning), and about one read after a branch
from a step of one of its cases, which a run that takes another case skips. It checks a module step's outputs
once the modules that are on have said what their step types give, and in a composite only the
expressions that name one of its own steps, since a composite's steps can also read those of the
workflow that runs it.

| `kind` | Keys | What it does |
| --- | --- | --- |
| `agent_task` | `agent`, `provider`, `model`, `prompt`, `skills`, `mcp`, `inputs`, `outputs` | Runs a turn of an agent (see [Agent steps](../workflows/README.md#agent-steps)); `inputs` sets inputs for its prompt alone. `outputs` is accepted but adds nothing, and Validate warns about it: an agent step gives `output`, `stdout`, `stderr` and `exit_code`. |
| `shell_command` | `command`, `env`, `writes` | Runs `command` with `/bin/sh -c`, without a sandbox (see [A project's environment](environment.md)). Text a person or an agent wrote, such as `inputs.prompt`, an `issue` or `pull_request` input or a step's output, goes in through `env`, as a variable the command reads (`"$PROMPT"`); a command that takes it directly doesn't load, nor does an `env` name with anything but letters, digits and `_`, or starting with a digit. `writes: false` says it doesn't change the run's files, which Bruk checks once it has run (see [Parallel blocks](#parallel-blocks)). |
| `approval_gate` | `prompt`, `choices` | Waits for a person, in the Inbox and the run view (see [Approval gates](#approval-gates)). |
| `composite` | `uses`, `with` | Runs a composite, with `with` as its inputs. |
| `loop` | `steps`, `repeat`, `max_attempts`, `exit_conditions`, `stop_conditions`, `wait_between`, `pass_previous_outputs`, `discard_file_changes` | Runs `steps` again (see below). |
| `branch` | `cases`, `else` | Runs the steps of the first case whose conditions hold, or `else`'s (see [Branches](#branches)). |
| `parallel` | `lanes`, `join`, `on_lane_failure`, `pick`, `on_merge_conflict` | Runs its lanes' steps at once (see [Parallel blocks](#parallel-blocks)). |
| `comment_on_issue` | `body` | Posts a comment on the run's pull request or issue through its original source. |
| `set_issue_status` | `add_labels`, `remove_labels`, `status` | Changes labels and state on the run's pull request or issue. GitHub accepts `open` and `closed` for both, and `not_planned` for issues only. |
| `open_pull_request` | `title`, `body`, `draft` | Opens a pull request from the run's branch with your `gh`, found on the `PATH` shell steps get (see [A project's environment](environment.md#what-commands-get)), titled with the workflow's name and run number when `title` is empty; `draft` goes over Project Settings' **Open pull requests as drafts by default**. Its transcript shows each `git` and `gh` command it runs, as a shell step's does, with its exit code and what it printed, the one that failed unfolded; when it fails for a reason no command printed, as without `gh`, on the default branch or without a Personal Access Token, the transcript says why. When the branch has an open pull request already, the step takes that one, and says so in its transcript. Its output is the pull request's address. |
| `fail` | `message` | Fails on purpose, with `message` filled in as the reason ("step '<name>' failed on purpose" when it's empty); its failure goes to the nearest `on_failure:` as any step's does (see [When a step fails](#when-a-step-fails)). |
| `module_step` | `uses`, `with` | Runs a step type a module adds (see [Module steps](../workflows/module-steps.md)). |

A loop `repeat`s `until_check_passes` (unless set), `fixed_count` or `for_each_item`, at most
`max_attempts` times (3 unless set). A `fixed_count` loop runs every attempt; the others end once
each of their `exit_conditions` holds, or, with none, once an attempt's last step exits 0. Each
condition compares a `step`'s `field` (`exit_code`, `stdout`, `stderr`, `status`, which is `ok` or
`failed`, `choice`, what was picked at an `approval_gate`, or any other output the step gives, such
as one a module step's type declares, or a branch's `case`) with `expected`, by an `operator`
(`equals`, `not_equals`, `contains` or `less_than`, which compares numbers). A condition reads only
the loop's own steps, those of a branch directly in it included, and Validate warns about one on any
other step, or on an output its step doesn't give. A step that fails inside a loop doesn't stop the attempt: the attempt goes on with the
next step, and the conditions judge it; a failure inside a block in the loop (a composite or a
branch) ends that block as failed, and the attempt goes on the same way. To skip the rest of an
attempt, put the later steps in a branch on the failed step's `status`.

`stop_conditions` end a loop early, when trying again won't help, such as a test command the shell
can't find (exit code 127) or can't run (126). They're conditions like `exit_conditions`, on the
loop's own steps, written as a [branch case's `when:`](#branches) is: a list, when all of them have
to hold, or `{ any: [ … ] }`, when one is enough. Once an attempt's last step is done, its exit
conditions are judged first, so an attempt that passes still passes. When it doesn't pass and its
stop conditions hold, the loop fails at once, without its other attempts ("loop 'Fix until tests
pass' stopped after attempt 1: steps.run_tests.exit_code = 127"), and that failure goes to its
`on_failure:` as running out of attempts does. They work in a `fixed_count` loop too, and a loop
without them never stops early. The built-in "Fix until tests pass" stops on 127 and 126:

```yaml
    stop_conditions:
      any:
        - { step: run_tests, field: exit_code, operator: equals, expected: "127" }
        - { step: run_tests, field: exit_code, operator: equals, expected: "126" }
```

The run view shows them under the loop as **Stop when**, and the workflow editor's loop inspector
edits them under **Stop early when**.

The loop's steps can read the attempt's number, `{{ loop.attempt }}`,
and the previous attempt's outputs, `{{ loop.previous.<id>.output }}`, which an agent step also gets
in its prompt, unless `pass_previous_outputs` is `false`. `discard_file_changes: true` undoes an
attempt's changes to tracked files before the next one starts, in a run's own worktree only; in the
project's checkout, Bruk keeps them and says so in the transcript. `wait_between` (`none` unless
set, `five_seconds`, `fifteen_seconds`, `thirty_seconds` or `one_minute`) is how long the run waits
before each attempt after the first, which its run view and the step's inspector say meanwhile
("Waiting 30 s before attempt 2"). Stop ends the wait at once. A held run that goes on at the start
of an attempt, even after Bruk restarted, starts it without waiting again. A loop that runs out of
attempts fails ("loop 'Fix until tests pass' exhausted 5 attempts"), and that failure goes to its
`on_failure:` (see below), or fails the run. A `fixed_count` loop never runs out of attempts, so
unless it has `stop_conditions`, Validate warns that its `on_failure:` steps never run.

### Approval gates

An `approval_gate` waits for a person, who answers it in the Inbox or the run's view and can send a
note with their answer. Unless it says otherwise, it offers **Approve** and **Request Changes**;
`choices` offers its own in their place, each with an `id` (lowercase letters, digits, `-` and
`_`) and the `label` its button shows:

```yaml
  - kind: approval_gate
    id: resolve
    name: Resolve the conflict
    prompt: The branch doesn't merge cleanly. Who resolves it?
    choices:
      - { id: agent, label: Send to an agent }
      - { id: myself, label: I'll resolve it }
```

A gate whose choices have an id that isn't one, the same id twice or no label doesn't load. In a
parallel block's `pick:` steps, `choices: lanes` offers **Keep <lane>** for each of the block's
lanes that succeeded instead, by the lane's id, each with the files it changed (see
[Parallel blocks](#parallel-blocks)); Validate refuses it anywhere else. **Stop
Run** is always offered too. Once answered, a gate gives `choice` (`approve`, `request_changes` or
the id of the choice picked), `output` (the note, empty without one), and `exit_code` (1 for
Request Changes, 0 otherwise); the steps after it read them as `{{ steps.<id>.choice }}` and so on,
and a loop's `exit_conditions` can test `choice`. Request Changes fails the gate, with the note as
the reason: directly in a loop, the attempt goes on and the loop judges it, as for any step that
fails there, so with the gate last another attempt starts, which reads the note as
`{{ loop.previous.<id>.output }}` (see
[Sending work back from a review](../workflows/README.md#sending-work-back-from-a-review)).

### Branches

A `branch` runs the steps of the first of its `cases` whose conditions hold, and then the run goes
on after it:

```yaml
  - kind: branch
    id: route
    name: Route the result
    cases:
      - id: green
        when:
          - { step: run_tests, field: status, operator: equals, expected: ok }
        steps:
          - { kind: open_pull_request, id: open_pr, name: Open pull request }
      - id: rework
        when:
          any:
            - { step: run_tests, field: stderr, operator: contains, expected: timeout }
            - { step: review, field: choice, operator: equals, expected: request_changes }
        steps:
          - { kind: agent_task, id: rework, name: Rework, agent: implementer, prompt: Try again }
    else:
      - { kind: comment_on_issue, id: report, name: Report, body: The tests failed. }
```

A case's `when:` is a list of conditions that all hold for it to be taken (with none, it always
is), or `{ any: [ … ] }`, where one holding is enough. Its conditions are a loop's exit conditions
(see [Steps](#steps)), and read what the steps before the branch gave: a step's `status` (`ok`, or
`failed` once it failed), a gate's `choice`, a module step's own outputs and so on. When no case
holds, the branch runs its `else:` steps, and without an `else:` nothing: the run goes on after
it. The steps of the cases it doesn't take are skipped, and the run view shows them as **Skipped**
(see [Branches](../workflows/README.md#branches)).

A case's `id` (lowercase letters, digits, `-` and `_`) is what the branch gives as
`{{ steps.<branch>.case }}` once it takes it, `case-<n>` for a case without one (`n` its place,
from 1); having run its `else:`, the branch gives `else`, and having run neither, nothing. A branch
with two cases of the same id, or one called `else`, doesn't load, and Validate reports one with no
cases. Validate warns about a step after the branch that reads a step of one of its cases, as a run
that takes another case skips it, and about a condition that reads an output its step doesn't give
or a step that doesn't always run before the branch.

A step that fails in a case fails the branch: its `on_failure:` takes the failure (see below), or
the failure goes on outwards. Directly in a loop, the branch's steps are the attempt's: the loop's
`exit_conditions` read them and the branch's `case`, and a failure in a case ends the branch while
the attempt goes on. A run is held for an agent that only a case's steps use once it takes that
case, not before (see [Held-back workflows](../workflows/held-runs.md#held-back-workflows)).

### Parallel blocks

A `parallel` block runs its `lanes` at once, each lane's steps in order, and the run goes on after
it once it's done:

```yaml
  - kind: parallel
    id: checks
    name: Checks
    join: all
    on_lane_failure: wait
    lanes:
      - id: lint
        steps:
          - { kind: shell_command, id: lint, name: Lint, command: npm run lint, writes: false }
      - id: review
        steps:
          - { kind: agent_task, id: review, name: Review, agent: reviewer, prompt: Review the change }
```

`join` says when it's done: `all` (unless set) once every lane is, `first` once one lane
succeeds, when Bruk stops the others, and `pick` once every lane is and its `pick:` steps have
chosen the one lane whose changes it keeps (see below). Under `all`, a lane that fails fails the
block, and `on_lane_failure` says what happens to the other lanes then: `cancel` (unless set)
stops them at once, and `wait` lets them finish first. Under `first` and `pick`, the block fails
only once every lane has, and a block that sets `on_lane_failure` doesn't load. A lane's `id` follows the rule for a case's
and needs only be unique in its block; a block with no lanes, a lane without an id or two lanes with
the same id don't load. Blocks nest anywhere: in a loop, a case, a composite or another block's
lane.

How many steps run at once is the workflow's `max_parallel_steps`, else Project Settings › Agents &
limits › **Steps at once**, else Settings › General › **Steps at once** (4 unless you change it),
from 1 to 16. Steps beyond it wait their turn and start in the order the workflow lists them. An
approval gate waiting for a person takes no slot.

A lane only reads the run's files when its agent steps run with a `read_only` sandbox (their
agent's, else the project's mode), its shell steps say `writes: false`, and its module steps are of
a type that doesn't write. A lane with any other step changes files, and works in a copy of the
run's files of its own: a worktree of the run's repository in the run's folder
(`lane-<block>-<lane>`), holding the files as they were when the block started, uncommitted
changes and files git doesn't track included. On a Mac whose disk can clone files, the copy costs
no space until a file changes. When the block is done, what the lanes it keeps changed comes into
the run's files, in the order the block lists them: every lane's under `join: all`, once every lane
succeeded, only the winner's under `join: first`, and only the picked lane's under `join: pick`,
once its `pick:` steps have picked it; a block that fails brings in none. Nothing
is committed, and the run's branch and git index stay as they were. Lanes whose changes conflict
go to the block's `on_merge_conflict:` steps (see below), or without them hold the run as **Merge
conflict** (see [Held runs](../workflows/held-runs.md#merge-conflicts)), and Validate warns about a
`join: all` block with more than one lane that changes files and no `on_merge_conflict:`. Such a block
needs the run's folder to be the top of a git repository with at least one commit: a run without
one fails at the block, before any of its steps start, saying why. Validate reports an
`open_pull_request` step in a lane, and Bruk doesn't run the workflow.
A shell step with `writes: false` is checked once it has run, in a lane or not: if it changed files,
Bruk puts them back and the step fails ("`lint` changed `src/app.ts` though it says
`writes: false`"). With other steps running beside it, any of which could have made the change,
Bruk checks once they've all ended (a step waiting for you before its session opens doesn't count),
and the last of them to end fails, naming them all ("`src/app.ts` changed while `lint` and
`review` ran, though they say they don't write"). One that checked out another branch holds the
run as Frozen (see [Held runs](../workflows/held-runs.md)).

A block gives `status` (`ok` or `failed`, and `merge_conflict` while a conflict at its end waits
for you or its `on_merge_conflict:` steps) and `lanes`, its lanes' outcome as text to read: a line
for each lane (`lint: ok, no files changed`, or `claude: ok, 3 files changed (+120 −14): src/app.ts,
src/db.ts, tests/db.test.ts`), with its last output under it. It gives `conflicts`, a line for each
file its lanes' changes conflicted in with the lanes that changed it (`src/app.ts (lint, test)`),
and `conflicts.files`, those files' paths alone, one to a line, for a shell step to read; both are
empty when nothing conflicted. Under `join: pick` it gives `picked`, the id of the lane its
`pick:` steps picked. For each lane it gives `lanes.<lane>.status` (`ok`, `failed` or
`stopped`) and `lanes.<lane>.output`, its last step's output, as well as `.changes`, what it
changed as in that line (the first ten files, then how many more), and `.diff`, its whole diff
from where the block started. A loop's
`exit_conditions` and a branch's conditions can test `lanes.<lane>.status`. The steps after the
block also read its lanes' steps, but a step in a lane can't read one in another lane of its block,
which runs at the same time: Validate reports it. It warns about a step after a `first` block that
reads a step of one of its lanes, which may have been stopped, and about a step after a `pick`
block, or in its `pick:` steps, that does, as that lane may have failed first and isn't kept
unless it's picked: read the block's `lanes.<lane>` fields instead.

A step that fails in a lane fails its lane, unless an `on_failure:` inside the lane takes the
failure; the block then fails as `join` says, and its own `on_failure:` takes that (see below). A run
held while lanes run is held with all of them (see [Held runs](../workflows/held-runs.md#parallel-blocks)).

`on_merge_conflict:` lists steps that run when the lanes' changes conflict as a `join: all` block
brings them in, in place of holding the run:

```yaml
  - kind: parallel
    id: checks
    name: Checks
    lanes:
      - id: lint-lane
        steps:
          - { kind: shell_command, id: lint, name: Lint, command: npm run lint -- --fix }
      - id: tests-lane
        steps:
          - { kind: agent_task, id: fix_tests, name: Fix tests, prompt: Make the tests pass }
    on_merge_conflict:
      - kind: agent_task
        id: resolve
        name: Resolve the conflict
        prompt: "Resolve the conflict markers in: {{ steps.checks.conflicts }}"
```

They run one after another in the run's files, as the block left them: what doesn't conflict is in,
and each file that does holds conflict markers. They read the block's `conflicts` and
`conflicts.files`, and its `status` is `merge_conflict` meanwhile. Once they're done, the run goes
on after the block, which gives `status` `ok`, when no file holds conflict markers any more;
otherwise it's held as **Merge conflict**, as without them. One of them that fails fails the block,
whose `status` is then `failed`: its `on_failure:` takes the failure, or it goes on outwards, the
run's error naming both ("parallel block 'Checks' had a merge conflict, and its on_merge_conflict
step 'Resolve the conflict' failed: …"). They are steps of the workflow, so their ids are unique
among its steps, and a step with the id of one of the block's lanes doesn't load. Under
`join: first` only the winner's changes come in, and under `join: pick` only the picked lane's, so
nothing conflicts, and Validate warns that they never run. See
[When lanes conflict](../workflows/README.md#when-lanes-conflict) for ways to use them.

`pick:` lists the steps of a `join: pick` block that choose the lane whose changes it keeps, once
every lane has finished and one of them succeeded:

```yaml
  - kind: parallel
    id: attempts
    name: Two attempts
    join: pick
    lanes:
      - id: claude
        steps:
          - { kind: agent_task, id: claude_fix, name: Fix (Claude), provider: claude, prompt: Fix the bug }
      - id: codex
        steps:
          - { kind: agent_task, id: codex_fix, name: Fix (Codex), provider: codex, prompt: Fix the bug }
    pick:
      - kind: approval_gate
        id: choose
        name: Choose a fix
        prompt: "Which fix should the run keep? {{ steps.attempts.lanes }}"
        choices: lanes
```

They run one after another in the run's files as they were when the block started, as no lane's
changes have come in yet, and read what the block gives: its `lanes`, and each lane's `status`,
`output`, `changes` and `diff`. The last of them names the lane: an approval gate with
`choices: lanes` by the choice a person picks, or an agent or shell step by its output, its reply
or what it printed, trimmed, which is to be a lane's id. Only the changes of the lane it names come
in, and the block gives its id as `picked` and `status` `ok`; the other lanes bring nothing in, and
their copies stay until the run ends. Only a lane that succeeded can be picked: a name that isn't
one fails the block, whose `status` is then `failed`, as does a `pick:` step that fails, and when
every lane fails, the block fails without them running; its `on_failure:` takes the failure, or it
goes on outwards. When the `pick:` steps changed the run's files themselves in ways that conflict
with the picked lane's changes, the run is held as **Merge conflict**. They are steps of the
workflow, so their ids are unique among its steps, and a step with the id of one of the block's
lanes doesn't load. Validate refuses a `pick` block without them, or whose last one can't name a
lane, and warns that they never run under another `join`. See
[Picking a lane](../workflows/README.md#picking-a-lane) for ways to use them.

### When a step fails

Any step or block (a `composite`, `loop`, `branch` or `parallel` step) can say what runs once it fails, in one form:

```yaml
  - kind: loop
    id: fix
    name: Fix until tests pass
    steps:
      - { kind: agent_task, id: implement, name: Implement fix, prompt: Fix it }
      - { kind: shell_command, id: run_tests, name: Run tests, command: npm test }
    on_failure:
      steps:
        - kind: comment_on_issue
          id: report_failure
          name: Report failure
          body: "Gave up. Latest test output: {{ steps.run_tests.stderr }}"
      then: fail
```

`steps` run once it fails, and `then` says how the run goes on after them: `fail` (unless set)
sends the failure on outwards, and `continue` goes on with the step after the one that failed. A
bare list of steps under `on_failure:` doesn't load; the error shows the `{ steps: …, then: … }`
form.

A failure goes to the nearest `on_failure:` outwards: the step's own, then that of each block
around it, the composite it is in included, and once there is none left the run fails. A step
failing inside a composite ends the composite, whose own `on_failure:` gets it. The transcript of
the step that failed says that its `on_failure:` steps run, and why, and they can read it: a step
that failed gives `exit_code` 1 and why in `stderr`. Once they are done, with
`then: fail` the run's error is the step's ("tests failed"); and an `on_failure:` step that fails
itself goes on outwards, past the handler it is in, the run's error naming both failures ("loop
'Fix' exhausted 2 attempts; then its on_failure step 'Report failure' failed too: …"). The
`on_failure:` steps of a step or block directly in a loop run, and then the attempt goes on,
whatever `then:` says: the loop judges the attempt, and Validate warns that `then:` there has no
effect. A step that reads an output of one whose `on_failure:` goes on with `then: continue` may
read nothing, as it may have failed, and Validate warns about it. Stopping a run, or a run held
before a step (see [Held runs](../workflows/held-runs.md)), runs no `on_failure:` steps; a run held
before one of them goes on there with the failure it handles. A run that failed at a shell
command, Open pull request or Comment on issue step, with or without `on_failure:` steps running
after it, can run that step again (see [Retry Step on a failed run](../workflows/README.md#retry-step-on-a-failed-run)).

A `fail` step fails on purpose, so a workflow can decide at run time to fail, or, inside an
`on_failure:` with `then: continue` around it, to go on. Older files with `nodes:`, a
`condition` step, or a loop's `on_exhausted` or `fallback` don't load: write them as above.

## Composites

A composite is steps a workflow runs as one step (`kind: composite`): `id` and `name`, which
every composite file has, `description`, `inputs` as a workflow's (the step's `with` sets them;
its steps see only these, not the workflow's inputs), `outputs` (by name, each filled in from its
steps' when it ends, the first in alphabetical order also being the step's `output`), and `steps`.
A composite can use others, but not itself, directly or by way of another: Bruk doesn't run a
workflow whose composites use themselves, and Validate reports it.

## bruk.yaml

`bruk.yaml` brings in definition packs: folders laid out as `.agents/bruk/` is, each with a name
that becomes its namespace. A pack's name follows the rule for ids, and can't be `builtin` or
`project`. A relative `path` is from the project's root; a `git:` source isn't supported.

```yaml
modules:
  - name: acme
    source:
      path: ../acme-definitions
```

A pack declared later wins over one declared earlier, and the project's own definitions win over
every pack. A pack that doesn't load (its folder isn't there, say), and a `bruk.yaml` that doesn't,
show on the Workflows page and in Project Settings › Workflows with the reason, and so does a
pack's file that doesn't load, named after the pack (`acme/workflows/ship.yaml`). The key is
`modules:` for compatibility; definition packs aren't Bruk modules (see
[Modules and definition packs](../modules/managing.md#modules-and-definition-packs)).
