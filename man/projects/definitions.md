# Definitions

A project keeps its own agents, skills, workflows and composites in its repository, under
`.agents/bruk/`. Bruk reads them from the project's checkout, together with its built-in ones,
those of the modules that are on (see [Definitions](../modules/definitions.md) in the module guide)
and those of the definition packs `bruk.yaml` brings in. The repository's own win, then the
packs', then the modules', then Bruk's built-in ones: an id means the first of those that has it,
and `<namespace>/<id>` reaches another one's (`builtin/reviewer`).

```text
.agents/bruk/
├── bruk.yaml             Built-in workflow setting and definition packs
├── agents/<id>.md        Agents: Markdown with YAML frontmatter
├── skills/<id>.md        Skills, or skills/<id>/SKILL.md
├── workflows/<id>.yaml   Workflows (.yaml or .yml)
└── composites/<id>.yaml  Reusable child machines (.yaml or .yml)
```

Use lowercase letters, digits, hyphens and underscores for definition IDs. A workflow or
composite needs an explicit root `id`. Set its display name in `meta.bruk.name`. An agent or
skill can take its ID from its filename or skill folder. Bruk derives a readable name if needed.

## Reloading definitions

By default Bruk watches each project's `.agents/bruk/` folder for changes to `bruk.yaml`,
workflows, composites, agents and skills, including when you switch branches. To turn this off for a
project, open **Project Settings › Workflows** and switch off **Reload project definitions
automatically**. You can always press **Reload** on the Workflows page.

New runs use the refreshed definitions. Running and held runs keep the versions they started
with. Reloading alone never starts a run. If you have unsaved changes, Bruk keeps your edits
and warns you when the saved workflow changes. Open the YAML view to compare the versions.
You can export your edits before reconciling them with the file on disk.

Use **Validate** to locate invalid fields and missing references. Check the Workflows page and
Project Settings › Workflows for definitions that didn't load. Correct the source and let Bruk
reload it, or press **Reload**.

Files with duplicate IDs in one folder compete in filename order. The first valid definition
wins. Keep just one per ID in each layer. Include the namespace to select a particular
layer. [Publish a draft](../workflows/README.md#duplicating-and-publishing) before running it.

## Agents

An agent's frontmatter says how it runs, and the text after it is its instructions. Edit the file, or
use [**Agents** in the project's sidebar](agents.md).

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
| `model` | The model it asks for, unless its step or chat names one. A step with neither asks for the project's **Model override**, when there is one. An alias such as `opus` follows the provider's default version; a full Claude ID [pins one version](#pinning-a-model-version). |
| `reasoning_effort` | Its effort, or the nearest its agent offers (see [Models and effort](../agents/README.md#models-and-effort)). |
| `sandbox` | `read_only`, `workspace_write` or `full_access`; else the project's mode. A chat's access goes over it. |
| `tools.allow`, `tools.deny` | The tools it may and may not use, in Claude's names and rule syntax (`Bash(git log:*)`, `mcp__linear`), meaning what they do to Claude: `Edit` covers `Write` and `NotebookEdit` too (see [Tool lists](../agents/README.md#tool-lists)). Name individual MCP tools in `tools.allow` to [review automatic changes for this agent](../agents/mcp-servers.md#allow-changes-for-one-agent). |
| `include_files` | Text files of the project whose text it gets after its own instructions (see [Included files](#included-files)). |
| `skills` | The skills whose instructions it gets after its own and the included files. |
| `subagents` | The agents it can hand work to (see [Subagents](../agents/subagents.md)). |
| `include_repo_instructions` | On by default. Set to `false` to skip [repository skills](#skills) and leave out the repository's settings, hooks and instruction files where the provider supports it. See [What an agent sees](../agents/README.md#what-an-agent-sees) for each provider's behavior. |
| `mcp` | The MCP servers it needs; it then gets only those (see [MCP servers](../agents/mcp-servers.md)). |

`extends` only adds to the agent it names: its instructions come after the base's, and its lists
(`include_files`, `skills`, `subagents`, `tools` and `mcp`) add to the base's. Its `provider`, `model`,
`reasoning_effort`, `sandbox` and `include_repo_instructions` fill in only what the base leaves
unset: one that would change what the base sets keeps the base's, and Validate warns about it for
each step that uses the agent. Its own `name` stands, and its `description` unless it has none. An
agent that extends its own id builds on the one it overrides, so a project's `reviewer` with
`extends: reviewer` builds on Bruk's.

### Pinning a model version

A provider can move an alias such as `opus` to a newer version. To keep a Claude agent on one version,
give `model` its full ID, `claude-<model>-<version>` with dashes in the version:

```markdown
---
name: Challenger
description: Challenges the issue before work starts.
provider: claude
model: claude-opus-5-5
reasoning_effort: medium
---
Challenge the issue.
```

The agent runs on Opus 5.5 with its own effort, whether the account lists that version under its full
ID or as an alias labelled `Opus 5.5`. When `opus` moves on, the agent stays on 5.5 while the account
still offers it. This is the same for runs you start and runs from issue intake.

If the account doesn't list the version or has listed no models yet, or the session can't be put on
it, the run is [held](../workflows/held-runs.md) before anything is sent and says which version is
unavailable. Bruk checks again just before each prompt, in case the session has moved to another
model since it opened, and before your reply is sent when it reopens a step's conversation. A chat
with the agent doesn't start or go on with another version either.
A [subagent](../agents/subagents.md#what-a-subagent-works-with)
still falls back to its parent's model when its own isn't offered or its session can't be put on it.

### Creating and editing agents in Bruk

Open **Agents** in the project's sidebar and choose **New Agent**, or select one of the project's
agents and choose **Edit**. The form has the instructions and every key above (`extends` is **Base
agent**), and says which values are set here, come from a base or are left to a default. **Save** writes `.agents/bruk/agents/<id>.md`, or the file the agent came from,
and changes only what you changed: comments, order and keys Bruk doesn't know stay. New chats and runs
use it from then on. If the file changed or was deleted since you opened it, Bruk keeps your edits and
asks what to do. See [Creating and editing agents](agents.md) for the rest, including the preview and
the estimate of an agent's size.

### Included files

`include_files` lists text files by their paths from the project folder:

```yaml
include_files: [docs/style.md, docs/testing.md]
```

Bruk adds the whole text of each under a heading with its path, after the instructions of the agent
and its bases and before its skills. A base's files come first, then the agent's own, in the order
they're listed. A file that's listed twice is added once. Bruk doesn't read a path or a link that's
only mentioned in the instructions or in an included file.

The files are read with the project's definitions, and watched like them. New chats and runs get the
text as it was last loaded. Running and held runs keep the text they started with.

A file must be UTF-8 text of at most 256 KiB inside the project. A link that leads out of it isn't
followed. An agent can include 32 files at most, with its bases'. If one is missing or can't be used,
chats and steps with the agent don't start and say which file it is. **Validate** and the
[agent editor](agents.md#including-files) name it too. The text goes to the agent's provider, so don't
include files with secrets.

## Skills

**Repository skills** are available to chats, workflow steps and subagents by default.
Check in `.agents/skills/<name>/SKILL.md` with a `name` and `description` in its YAML
frontmatter and instructions below. For example, a `commit` skill can describe when to use
the project's commit procedure. Bruk lists each skill's name, description and path when a
session opens or reopens. The agent reads the file in its working directory when the skill
applies. You don't need a `skills:` entry or a separate copy for each provider.
Bruk skips symbolic links and malformed frontmatter. Keep the frontmatter under 32 KiB.
Bruk warns if the skill list reaches its 32 KiB limit and leaves out the remaining entries.

**Bruk skills** in `.agents/bruk/skills/` and other definition sources use Markdown with
`id`, `name` and `description` in the frontmatter. Bruk adds the full instructions of the
skills named in an agent's or step's `skills:` list after the agent's own instructions,
even with `include_repo_instructions: false`. A missing Bruk skill on a step, its agent
or one of its declared subagents prevents the step from starting. **Validate** flags
missing skills named by a step or its agent's subagents.

## Workflows

A workflow declares its initial state and the transitions between states. See
[Authoring a workflow](../workflows/statecharts.md) for a first machine, canvas editing, notes,
expressions and worked examples. This workflow shows the source and target branches of a
selected pull request.

```yaml
id: show-branches
meta:
  bruk:
    name: Show branches
    inputs:
      patch: {type: pull_request, required: true}
initial: show
states:
  show:
    invoke:
      id: show_branches
      src: bruk.shell
      input:
        writes: false
        command: 'printf "%s -> %s\n" "$HEAD_BRANCH" "$BASE_BRANCH"'
        env:
          HEAD_BRANCH: "{{ inputs.patch.branch }}"
          BASE_BRANCH: "{{ inputs.patch.base }}"
      onDone: {target: done}
  done: {type: final}
```

### Inputs

Declare arguments under `meta.bruk.inputs`. Give each one a type and optionally a description,
a default or `required: true`. Save before opening **Run…**. A string appears as a text box.
An `issue` or `pull_request` opens a work picker. Check the source as well as the number.
Pull request runs require an isolated checkout.

For an input named `patch`, use `inputs.patch.number`, `.key`, `.title` and `.body` to read the
number, display key, title and body. A pull request also has `.url`, `.branch` and `.base`.
Use `prompt: "{{ inputs.patch.prompt }}"` for the prepared task text. Pass untrusted values through the
shell environment and quote their expansions as above. `inputs.run.title` gives the run title.
A pull request takes precedence over an issue.

**Start** waits for required values. [Intake](issues.md#intake) fills the first matching
work input in alphabetical order. Every other input needs a default or must be optional.
Turning a workflow off prevents new starts through both routes. Existing runs can finish.

### Steps

A step is a state's invocation. Give it a stable `invoke.id`, a registered `invoke.src` and the
operation's arguments under `invoke.input`. The registry supplies their types, result fields,
workspace requirements and capabilities to the editor, validator and runner. For an unknown
source, check spelling in the palette, enable the contributing module or restore the missing
composite, reload and validate. Recheck the project's access before running.

| Source | Use |
| --- | --- |
| `bruk.agent` | Supply a prompt and optionally an agent, model, skills or MCP servers. |
| `bruk.shell` | Supply a command, optional environment and `writes: false` for read-only work. |
| `bruk.gate` | Ask for a decision and read its choice and note. |
| `bruk.comment` | Send `body` to the selected work item. |
| `bruk.status` | Set status or change labels with `add_labels` and `remove_labels`. |
| `bruk.fail` | End with an explicit failure message. |
| `module/bruk.openrouter/model_call` | Send a [model request](../workflows/module-steps.md). |
| `composite/review-and-open-pr` | Run the child machine below. |

### Opening a pull request

This example **commits and pushes** the run branch after approval. Use an isolated worktree
and [check Git and GitHub CLI access](environment.md#git-and-github-in-shell-steps) first.

```yaml
id: publish-change
meta:
  bruk:
    inputs:
      title: {type: string, default: Review this change}
initial: publish
states:
  publish:
    invoke:
      id: publish_change
      src: composite/review-and-open-pr
      input: {summary: "{{ inputs.title }}"}
      onDone: {target: done}
  done: {type: final}
output: {url: "{{ steps.publish_change.pr_url }}"}
```

Remove the entire `input` line to use the child's default summary, `Automated workflow changes`.
The caller reads the published `pr_url`. The child's internal shell result stays private.

### Approval gates

Use `invoke.onDone` to route `event.output.choice` to different states. The default answers are
`approve` and `request_changes`. See [Approval and waiting cycles](../workflows/statecharts.md#approval-and-waiting-cycles).

### Branches

Put guarded transitions in an ordered array. Follow them with a fallback. A guard on
`onDone` tests the completed result. Use `always` to decide from already available data.

### Parallel blocks

A state with `type: parallel` starts each child region. Give each region an initial state
and separate fields for its updates. See [Parallel reviews](../workflows/statecharts.md#parallel-reviews).

### When a step fails

Choose how to handle completed negative results, execution errors and timeouts independently.
See [Failure and bounded retries](../workflows/statecharts.md#failure-and-bounded-retries).

## Composites

Save a child machine under `.agents/bruk/composites/`. Declare its parameters under
`meta.bruk.inputs` and published result types under `meta.bruk.outputs`. Compute those fields in
the machine's root `output`. For example, Review and open PR declares a string output `pr_url`
and computes it from `{{ steps.open_pr.stdout }}`.

Each call starts its own scope. A child cannot read caller steps, even if the IDs match.
If a required parameter is missing, add an explicit mapping such as
`input: {summary: "{{ steps.plan.output }}"}` to the caller after the plan completes, or
declare a suitable default in the child. Repeat the mapping at each nested call.

## bruk.yaml

In **Project Settings › Workflows**, turn off **Built-in workflows** to remove Bruk's
workflows from this project's lists, templates and pickers. Existing runs keep going. Queued
work assigned to a built-in workflow waits until you choose another workflow or turn built-in
workflows back on. Project workflows can still use built-in
agents, skills and composites such as `builtin/planner` and `composite/builtin/review-local-change`.

Bruk saves `builtin_workflows: false` in `.agents/bruk/bruk.yaml` at the repository root,
creating the file if needed. Commit and push it to share the setting. Teammates get it when
they clone the repository or pull and reopen the project. Turn the switch back on to restore
the workflows. They are on by default when the file or key is absent.

The same file can bring in definition packs. Each pack is a folder laid out like `.agents/bruk/`.
Its name becomes its namespace and follows the rule for IDs. The names `builtin` and `project`
are reserved. A relative `path` starts at the repository root. Bruk only loads packs from disk.

```yaml
builtin_workflows: false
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
