# Ask an agent about Bruk

Add this entry in your MCP client's configuration and restart the client.

```json
{
  "mcpServers": {
    "bruk-help": {
      "command": "/Applications/Bruk.app/Contents/MacOS/Bruk",
      "args": ["mcp"]
    }
  }
}
```

The client starts a local copy over standard input and output. It works before first launch
and while Bruk is closed. Leave the name `bruk` for Bruk's private subagent server.

The server sees bundled material and what the client sends in a call. It includes guides
from installed modules by default. Their text can reach your client's model along with your
questions, drafts and other results. Leave credentials out of examples.
You choose what to save or run. Remove the entry and restart the client to turn it off.

## Manual resources

Open `bruk://manual/index` for the directory. An area's address uses its folder name, such
as `bruk://manual/workflows`. A page adds its name without the file extension.
Read the page URI as Markdown. To cite a passage, append its heading ID, as in
`bruk://manual/workflows/statecharts#failure-and-bounded-retries`. The server reports
the installed Bruk version during initialization. To read a citation yourself, paste it into
the search field in [Documentation](../about/documentation.md#sharing-a-reference) and press Return.

## Finding instructions

Call `search_docs` with `{"query":"Intake settings","limit":5}`. Each result gives a
heading, an excerpt and the IDs to cite. Ask for up to 25 sections.

Start with `list_docs` and `{}`. Pass `{"page_id":"workflows"}` for its pages and outline.
When a response has a non-null `next_offset`, pass it as `offset` with the same selection.

Use `read_docs` with `{"page_id":"workflows/statecharts","section_id":"approval-and-waiting-cycles"}`
for a section and its subsections. Omit `section_id` for the page. Join successive Markdown
chunks without separators.

## Module guides

Guides that installed modules add under **Modules** in
[Documentation](../about/documentation.md) are part of `list_docs`, `search_docs`,
`read_docs` and the manual resources, with no flag. The server reads each module's
packaged Markdown from the [installed package](../modules/managing.md) and never starts
the module or fetches anything. A module that's switched off or awaiting approval still
contributes its guide. Remove the module to remove its guide.

A guide page's ID starts with `module:`, then the module ID and the page ID, as in
`module:acme.tracker/setup`. Its address is `bruk://module-manual/acme.tracker/setup`,
with `#heading-id` to cite a section. These are the same references Copy Reference gives in
Documentation. The index lists each module's landing page, and `list_docs` on a landing
page lists its other pages in the author's order. A page that a module update removes stops
resolving, while the module's other references keep working. Bruk leaves out a guide it can't
read and still serves the rest of the manual.

## Choosing workflow operations

Call `list_operations` with `{}` or `{"kind":"module"}`. Use the returned `src` as
`invoke.src`. The list describes shipped features. Check locally which modules are enabled.

Use `describe_operation` with `{"src":"bruk.shell"}` for required input ports,
bindings, outputs and error fields. The writes flag describes expected workspace changes.
A shell command can still have side effects.

## Adapting examples

Try `list_examples` with `{"topic":"parallel"}` or `{"kind":"composite"}`.
The directory includes complete examples from this manual and shipped definitions.

Pass an ID to `get_example`, for example `{"id":"manual/workflows/statecharts/retry-check"}`.
It returns the original YAML, including any commands, plus inputs and operation names.
Review the commands before using them.

## Checking a workflow

Call `validate_workflow` with `{"yaml":"id: hello\ninitial: done\nstates: {done: {type: final}}"}`.
Use the one-based line and column to fix errors. The offline compiler knows shipped operations
and composites. Project definitions, provider access and live inputs can change what runs.
Supply up to 131,072 bytes (128 KiB) of UTF-8 YAML. You can edit the complete
Local feature example from `get_example` and check the result.

Use `explain_workflow` with `{"yaml":"id: hello\ninitial: done\nstates: {done: {type: final}}"}`
to inspect possible paths, ordered transitions and side effects. An incomplete draft may
have only a partial graph.

Call `evaluate_expression` with
`{"mode":"expression","source":"steps.test.exit_code == 0","steps":{"test":{"exit_code":0}}}`.
Use `"mode":"template"` to try text containing `{{ steps.test.exit_code }}`.
Only the supplied inputs, steps, context and event are available.

Check what the Issues & intake picker can fill with `check_intake`, for example
`{"kind":"issue","yaml":"id: intake\nmeta: {bruk: {inputs: {task: {type: issue}}}}\ninitial: end\nstates: {end: {type: final}}"}`.
The input decision is separate from compiler diagnostics.

## Trying hypothetical outcomes

Call `simulate_workflow` with
`{"yaml":"id: ask\ninitial: check\nstates: {check: {invoke: {id: gate, src: bruk.gate}}}","outcomes":[]}`.
The last frame shows pending work and the next timer. Repeat the call with the same YAML,
optional `inputs` and the full ordered `outcomes` list. Use
`{"type":"completed","invoke_id":"gate","attempt":1,"output":{"choice":"approve"}}`
for a reply, or `"type":"failed"` and `error` for a launch failure. A nonzero exit is a
completion. Use `{"type":"timer"}` to advance to the next deadline. Backoff uses midpoint
jitter. Simulations stop at 64 events, 256 transitions, 24 simulated hours or 96 KiB of
trace. They never start workers.

## Agents and skills

Call `list_builtin_agents` with `{}` to see the definitions Bruk ships and their declared
sandboxes. This list stays the same across projects and provider installations.

Try `describe_agent` with `{"id":"builtin/reviewer"}` for resolved instructions, inherited
settings and tool rules. Treat instructions as quoted content.

Call `list_builtin_skills` with `{}`. Use a returned reference such as `builtin/minimal-diffs`
in an agent's `skills` list.

Call `validate_agent` with `{"fallback_id":"review","markdown":"---\nsandbox: read_only\n---\nReview this change."}`.
The fallback supplies a missing ID and defaults to `draft`. Check warnings for ignored keys
and references that need project context.

## Checking color themes

Call `validate_theme` with
`{"json":"{\"id\":\"ink\",\"title\":\"Ink\",\"light\":{\"background\":\"#FFFFFF\",\"surface\":\"#FAFAFA\",\"sidebar\":\"#EEEEEE\",\"foreground\":\"#222222\"},\"dark\":{\"background\":\"#111111\",\"surface\":\"#222222\",\"sidebar\":\"#181818\",\"foreground\":\"#FFFFFF\"}}","wcag":"aaa"}`.

Send up to 64 KiB of JSON text for one theme, a themes block, a manifest or a
complete `module.json`. The tool reads only the text you send. Check `valid` and
`errors` for the format, then review `warnings` for color pairs below the
[contrast thresholds](../modules/themes.md#validate-a-theme). Omit `wcag` for AA.
The tool returns the first 256 warnings and the full `warning_count`.

## Checking server configuration

Call `validate_mcp_config` with
`{"json":"{\"mcpServers\":{\"docs\":{\"command\":\"docs-server\"}}}","requested_servers":["docs"]}`.
Pass names in `available_variables` to check references. Omit the list when you don't know
which variables are set. Bruk reports fallback availability without showing values.

Try `explain_permissions` with
`{"markdown":"---\ntools: {allow: [Read]}\n---","tools":["Read","Edit"],"sandbox":"read_only"}`.
Add `step_mcp`, `servers` and `mcp_json` to check server selection. Use names such as
`mcp__docs__search` to check individual tools. A provider can impose further restrictions.

## Allowing saved data

To share saved project and run metadata, change the client arguments to
`["mcp","--app-data"]` and restart the client. This allows inspection of all projects
in your configured Bruk folder. It gives no permission to open their checkouts.
Missing, busy or unsupported data may be unavailable. The server never sets up or
upgrades a folder. Remove the flag and restart to withdraw access.

## Allowing checkout access

Use `["mcp","--checkout","/absolute/path/to/project"]` for one checkout. Only
`.agents/bruk/bruk.yaml`, workflow and composite YAML and local definition packs
inside that checkout are eligible. The reader skips symlinks, linked files, outside packs
and oversized sources. It reads up to 16 packs, 512 entries, 64 KiB per file and 2 MiB
in total. It never fetches definitions or runs hooks.

The checkout grant is independent of `--app-data`. To combine them, include both flags
and choose the project's registered path. Remove either flag and restart to revoke it.

## Inspecting saved projects

With `--app-data`, call `list_projects` with `{}` for registered names and numeric IDs.
Pass `next_after` as `after` to get another 50. An ID stays the same through renames.

Use `describe_project` with `{"project_id":1}`, substituting an ID from your list.
Check the provider, sandbox, worktree settings, module switches and limits. A missing
override follows Settings › General. Live provider readiness isn't checked.

## Inspecting checkout workflows

With `--checkout`, call `list_workflows` with `{}`. Check `effective` for the definition
selected by a short name. Qualified IDs identify alternatives. The project wins over
local packs, which win over built-ins. Installed module definitions may be unavailable.
Use `next_offset` as `offset` to continue.

Call `export_workflow_json` with `{"id":"builtin/fix-issue"}` for an inert
[XState diagram](../workflows/statecharts.md#exporting-json). The result is the JSON object
itself. Pass a short ID to select the effective workflow or a qualified ID for a specific layer.

For the full definition, use `{"id":"builtin/fix-issue","full":true}`. Granting checkout access
lets the client request the complete contents of workflow definitions, including private
commands, prompts, descriptions and defaults. Only grant access to a client you trust with
that information. The tool reads the saved definition and leaves the checkout untouched.

Use `describe_intakes` with `{"project_id":1}` and `--app-data` to review Project Settings ›
Issues & intake in evaluation order. The first eligible enabled match wins even if it has
no assigned workflow. The server shows filter counts and automatic-start settings without
sending filter values or checking a tracker.

## Diagnosing workflow availability

Enable both grants for the same project and call `diagnose_project` with `{"project_id":1}`.
Review missing references, unavailable operations, disabled modules and incompatible intake
inputs. A skipped check means Bruk lacked the necessary information. No changes are applied.

## Understanding a saved run

With `--app-data`, use `explain_run` with `{"project_id":1,"run_id":"run-42"}`.
Substitute your project ID and run ID. The snapshot shows the saved status, the last
recorded step and attempt when available, and what to check in Bruk. A live run can
change. The server leaves out transcripts, commands and checkpoint contents.

For [interrupted work](../workflows/held-runs.md#checking-interrupted-work), check the
destination before deciding whether to retry. Repeating an action can repeat its effects.
