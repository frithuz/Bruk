# Definitions

A project keeps its own agents, skills, workflows and composites in its repository, under
`.agents/bruk/`. Bruk reads them from the project's checkout, together with its built-in ones,
those of the modules that are on (see [Definitions](../modules/definitions.md) in the module guide)
and those of the definition packs `bruk.yaml` brings in. The repository's own win: an id it uses
means its definition, and `<namespace>/<id>` reaches another one's (`builtin/reviewer`).

```text
.agents/bruk/
├── bruk.yaml             Definition packs
├── agents/<id>.md        Agents: Markdown with YAML frontmatter
├── skills/<id>.md        Skills, or skills/<id>/SKILL.md
├── workflows/<id>.yaml   Workflows
└── composites/<id>.yaml  Composites: steps a workflow runs as one
```

Ids are lowercase letters, digits, `-` and `_`, and are the file's name unless it says otherwise.
A workflow or composite file with a key Bruk doesn't read doesn't load; an agent file with one
loads, and Bruk warns about the key, since other tools read these files too. Validate in the
workflow editor reports what's wrong with a workflow and with the agents, skills and composites its
steps use.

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
| `name` | Its name as Bruk shows it; else its id, capitalised (`test-writer` reads Test Writer). |
| `description` | What it's for. An agent that can start it as a subagent reads this. |
| `extends` | The agent it builds on (see below). |
| `provider` | The agent it runs on (`claude`, `codex`, `antigravity` or another module's), unless its step or chat names one. |
| `model` | The model it asks for, unless its step or chat names one. |
| `reasoning_effort` | Its effort, or the nearest its agent offers (see [Models and effort](../agents/README.md#models-and-effort)). |
| `sandbox` | `read_only`, `workspace_write` or `full_access`; else the project's mode. A chat's access goes over it. |
| `tools.allow`, `tools.deny` | The tools it may and may not use, in Claude's names and rule syntax (`Bash(git log:*)`, `mcp__linear`). |
| `skills` | The skills whose instructions it gets after its own. |
| `subagents` | The agents it can hand work to (see [Subagents](../agents/subagents.md)). |
| `include_repo_instructions` | `false` leaves out the repository's `CLAUDE.md` or `AGENTS.md`. |
| `mcp` | The MCP servers it needs; it then gets only those (see [MCP servers](../agents/mcp-servers.md)). |

`extends` only adds to the agent it names: its instructions come after the base's, its lists
(`skills`, `subagents`, `tools` and `mcp`) add to the base's, and its other keys fill in only what
the base leaves unset. One that would change what the base sets keeps the base's, with a warning.
An agent that extends its own id builds on the one it overrides, so a project's `reviewer` with
`extends: reviewer` builds on Bruk's.

## Skills

A skill is instructions an agent or step gets on top of its own: a Markdown file with `id`, `name`
and `description` in its frontmatter and the instructions after it. Only the skills an agent's or a
step's `skills:` names reach it.

## Workflows

```yaml
id: review
name: Review
description: Reviews a change.
triggers:
  work_queue: false
inputs:
  prompt:
    required: true
    description: What to review.
max_concurrent_subagents: 2
nodes:
  - kind: agent_task
    id: review
    name: Review the change
    agent: reviewer
    prompt: Review {{ inputs.prompt }}
```

| Key | What it says |
| --- | --- |
| `id`, `name`, `description` | Its id, when it isn't the file's name, its name and what it does. |
| `draft` | `true` makes it a draft: listed under Drafts, and off in Project Settings until turned on. |
| `triggers.work_queue` | Whether it takes issues from the work queue; `true` unless set. |
| `triggers.ad_hoc` | Whether it can be run for a task you type; `true` unless set. |
| `triggers.issue_labels` | The labels of the issues it picks up. |
| `inputs` | Its inputs by name, each with a `type` (`string` unless set), whether it's `required`, a `default` and a `description`. |
| `max_concurrent_subagents` | How many [subagents](../agents/subagents.md) each of its agent steps runs at once, over Project Settings' and Preferences'. A whole number of at least 1, or the file doesn't load; more than 16 runs 16. |
| `nodes` | Its steps, in order. |

### Steps

Each step has a `kind`, an `id` (lowercase letters, digits, `-` and `_`) and a `name`. A prompt,
body or title can bring in `{{ inputs.<name> }}` and what an earlier step gave:
`{{ steps.<id>.output }}`, and `.stdout`, `.stderr` and `.exit_code`.

| `kind` | Keys | What it does |
| --- | --- | --- |
| `agent_task` | `agent`, `provider`, `model`, `prompt`, `skills`, `mcp`, `inputs` | Runs a turn of an agent (see [Agent steps](../workflows/README.md#agent-steps)); `inputs` sets inputs for its prompt alone. |
| `shell_command` | `command`, `env` | Runs `command` with `/bin/sh -c`. Text a person or an agent wrote, such as `inputs.prompt` or a step's output, goes in through `env`, as a variable the command reads (`"$PROMPT"`); a command that takes it directly doesn't load. |
| `approval_gate` | `prompt` | Waits for a person, in the Inbox. |
| `composite` | `uses`, `with` | Runs a composite, with `with` as its inputs. |
| `loop` | `steps`, `repeat`, `max_attempts`, `exit_conditions`, `wait_between`, `pass_previous_outputs`, `discard_file_changes`, `on_exhausted`, `fallback` | Runs `steps` again (see below). |
| `comment_on_issue` | `body` | Comments on the run's issue. |
| `set_issue_status` | `add_labels`, `remove_labels`, `status` | Changes the run's issue's labels, and its state in the tracker's own words (GitHub: `open`, `closed` or `not_planned`). |
| `open_pull_request` | `title`, `body`, `draft` | Opens a pull request from the run's branch. |
| `condition` | `expression` | Gives `expression`, filled in, as its output. |
| `module_step` | `uses`, `with` | Runs a step type a module adds (see [Module steps](../workflows/module-steps.md)). |

A loop `repeat`s `until_check_passes` (unless set), `fixed_count` or `for_each_item`, at most
`max_attempts` times (3 unless set), waiting `none`, `five_seconds`, `fifteen_seconds`,
`thirty_seconds` or `one_minute` between attempts. Each of its `exit_conditions` compares a
`step`'s `field` (`exit_code`, `stdout`, `stderr` or `status`) with `expected`, by an `operator`
(`equals`, `not_equals`, `contains` or `less_than`). Its steps can read the attempt's number,
`{{ loop.attempt }}`, and the previous attempt's outputs, `{{ loop.previous.<id>.output }}`,
unless `pass_previous_outputs` is `false`; `discard_file_changes: true` undoes an attempt's
file changes before the next one starts. Out of attempts, it does what `on_exhausted` says: `fail_run` (unless
set), `go_to_fallback_step` (its `fallback` step), `ask_approval` or `continue_next`.

## Composites

A composite is steps a workflow runs as one step (`kind: composite`): `id`, `name` and
`description`, `inputs` as a workflow's (the step's `with` sets them), `outputs` (by name, each
filled in from its steps' when it ends, the first also being the step's `output`), and `nodes`.

## bruk.yaml

`bruk.yaml` brings in definition packs: folders laid out as `.agents/bruk/` is, each with a name
that becomes its namespace. A relative `path` is from the project's root.

```yaml
modules:
  - name: acme
    source:
      path: ../acme-definitions
```

A pack declared later wins over one declared earlier, and the project's own definitions win over
every pack. The key is `modules:` for compatibility; definition packs aren't Bruk modules (see
[Modules and definition packs](../modules/managing.md#modules-and-definition-packs)).
