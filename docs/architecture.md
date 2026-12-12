# Architecture

Bruk is a Rust workspace of crates under `crates/`, built into one macOS app with
[Native Shell](https://nsh.dev) (`nsh.json` is its manifest).

## Layers

- **App**: `factory-desktop` is the binary and the workspace's default member; it starts
  `factory-app`, the AppKit application, with its fonts, icon and build flags. `factory-store` holds
  the app's state, and the views are `factory-ui-kit`, `factory-ui-common` (which also draws modules'
  settings and views), `factory-ui-chat`, `factory-ui-workflows`, `factory-ui-ops` and
  `factory-ui-preferences`.
- **Domain**: `factory-types`, `factory-config` (the Bruk folder), `factory-secrets`,
  `factory-workflows` (the workflow engine), `factory-runner` (runs steps), `factory-chat`,
  `factory-storage` (SQLite persistence), `factory-github` and `factory-machines`. None of them
  depends on the UI or AppKit, so they build and test on Linux too. `factory-core` re-exports them
  under one name for the app's headless UI tests.
- **Modules**: `factory-module-api` is the API a module implements, `factory-modules` is the host
  that loads modules and gives them host services, and `factory-acp` is the shared Agent Client
  Protocol client the agent modules use. The built-in modules are `factory-module-claude`,
  `-codex`, `-antigravity`, `-github`, `-itsaplan` and `-openrouter`.
- **Support**: build flags (`factory-flags`), system logging (`factory-logging`), self-update
  (`factory-updater`), fonts (`factory-fonts`) and the licenses of what Bruk ships
  (`factory-licenses`). `factory-nsh-runners` holds no code and is never
  built: it locks the crates of the workspace nsh builds the app through, so pnpm vendors them
  (see [Building](building.md)).

## Licenses of what Bruk ships

`factory-licenses` holds the notices for what others made that Bruk ships (BRUK-71):

- the Atkinson Hyperlegible fonts' license, from `factory-fonts/ATKINSON-LICENSE.txt`;
- the Rust standard library's notices, which every Rust program builds in: the
  `share/doc/rust/COPYRIGHT-library.html` the toolchain ships for that, as text, with each crate's
  notice kept once for all the crates that ship the same one;
- every Rust crate the app is built with, grouped by the license Bruk uses it under, with each
  crate's copy of that license, or the license's standard text, marked as such, for a crate that
  ships none;
- and what those crates embed from elsewhere under licenses of its own: the syntax definitions and
  themes of two-face, whose licenses it keeps in `generated/acknowledgements_full.bin`.

Bruk › Licenses… shows them, and the binary prints them as text when started as
`<binary> license`, which every entry point checks for first, before the relay's flag (see below).

Its build script (`build/`) lists the crates with cargo-about, from the crate the app is built
from: `factory-desktop` under Cargo, and nsh's macOS runner (`rust-macos` in the workspace nsh
writes in `.nsh`) under `nsh run` and `nsh package`, which `scripts/nsh.sh` names in
`BRUK_LICENSES_APP_MANIFEST`. The runner links `nsh-macos-app`, which `factory-desktop` doesn't.
`factory-nsh-runners` can't stand in for it: it locks nsh's crates under `cfg(any())`, which
cargo-about (and cargo-deny) never follow. The list leaves out dev-dependencies, Bruk's own crates
and crates only other platforms use, and keeps build dependencies and proc macros, which err on the
side of listing. Agents Bruk installs at run time aren't redistributed, so they aren't listed.

Where cargo-about can't read a crate's license files alone, and so would list the license's standard
text, the build script lists the crate's files itself (`build/clarify.rs`, by their paths in the
crate's package). It also adds the licenses of code crates build in from elsewhere: Oniguruma's, in
`onig_sys`. It reads them from whatever version of the crate the app is built with, so updating a
crate needs nothing there unless the update moves one of those files.

Then it checks the notices hold what has to ship, for as long as what needs it is in the app: it
looks only at the crates on the list, so a notice stops being asked for once its crate leaves. A
release build, or any build in CI, fails when:

- a crate ships a license file of its own but is listed with the license's standard text;
- a crate that builds in code from elsewhere is on the list but that code's license file can't be
  read;
- two-face is on the list but its works' licenses can't be read;
- or the toolchain's standard library notices can't be read.

None of these looks at a version, or at the words of a license, so a dependency or toolchain update
alone fails the build only when it really leaves Bruk unable to ship a notice it has to. That
happens when it moves a license file, ships one cargo-about can't read, or changes how two-face or
the toolchain store theirs. A clarified file that has gone missing only gets a warning: the
standard-text check decides whether that matters. The build script reads two-face's file itself
rather than through two-face, which as its dependency would keep two-face on the list after the app
stopped using it.

The licenses Bruk takes crates under are `accepted` in the crate's `about.toml` and
`licenses.allow` in `deny.toml`, which its tests keep the same: those its crates used when the
list came in. A crate under any other fails CI's `cargo deny check licenses`, and the build that
lists it.

## Everything goes through modules

Every agent and integration is a module, in every build. The runner and chat see only the module
API: they reach agents through the module host, which stands between modules and the rest of Bruk.
The host checks manifests and capabilities, provides processes, folders, downloads, settings and
Keychain secrets, removes secrets from everything a module says, answers agents' permission
requests from the sandbox mode and the project's network policy, and checks read-only steps or
runs them in throwaway copies. Work
takes the host when it reaches an agent, not when it's queued, so work started while modules load,
or while a host for another Bruk folder starts, waits for it.

## One change at a time to a repository's worktrees

Throwaway copies, runs' and chats' worktrees, and their cleanup add, remove and prune worktrees of
the same repositories from many threads, and git fails when two of those, or a branch deletion,
meet in one repository's `.git/worktrees/`. So all of them go through `factory_modules::worktrees`,
which keeps a lock per repository (keyed by its common git dir) for the whole process, and holds
it only for the change itself, whose git calls are time-limited. A worktree is registered under the
lock with `--no-checkout`, then checked out and its `post-checkout` hook run without it, so a slow
checkout, Git LFS download or hook never holds up a subagent's copy (BRUK-190).

## Bruk's own MCP server

Bruk can give a session tools of its own (BRUK-110; subagents' start and wait tools use it), which
the agent calls as an MCP server named `bruk`. The agent starts a relay over stdio, which connects
to a Unix socket the host opens for that session, in a `0700` folder per host under `$TMPDIR`, and
sends the session's token first. A socket can't be reached from another machine, another user or
a web page, which a loopback HTTP port could be, and its `0600` mode in a `0700` folder keeps it
to the user's own processes. The token alone doesn't keep those out, a command the model runs
outside a sandbox among them: it's in the relay's environment, which they can read (`ps -E`), and
for Codex also in codex-acp's own for the whole session, since Codex is given the server in
`CODEX_CONFIG` (the commands Codex runs don't inherit that variable, but `ps -E` shows it on the
adapter). What does is that a socket serves one connection with its token at a time, and the relay
connects as soon as the agent starts it, so a process that reads the token after that is refused
while the relay runs. Before the relay connects (for Codex, from the moment its adapter starts), or
after its connection drops and before the agent starts it again, a process with the token could get
in, and start subagents in that session, in its mode and at its cost. A socket keeps a few
connections at most waiting for the token, 10 s each, and closes the rest as they come.

Codex merges the session's MCP settings key by key over the repository's `.codex/config.toml`.
A session with the relay refuses any repository `[mcp_servers.bruk]` before launch. Without the
relay, the repository's entry is disabled. A project server defined in both the MCP file and
the repository's Codex config moves into `CODEX_CONFIG` so Bruk can set its tool approvals.
Its `env` and `http_headers` values, including literal secrets from the MCP file, are then
visible in the adapter's environment to same-user processes through `ps -E`. Bruk refuses
`env_http_headers`, `bearer_token_env_var` and `env_vars` on those servers because they read
variables from the adapter. The caller can retry without the affected project server (BRUK-209).

The relay is the app's own binary in helper mode, `<binary> --bruk-mcp-relay <socket>`, so nothing
more ships. Every build looks for that flag (`McpRelay::run_if_asked`) before it starts the app:
under `cargo run` in `factory-desktop`'s `main`, and under `nsh run` and in the app `nsh package`
builds in `factory-app`'s native module, which the `main` nsh generates calls before it starts the
app and which is the only code of Bruk's that runs before then. The host gives agents the running
binary as the relay only once that check has run in its process (`McpRelay::current_exe`), so a
build whose entry point doesn't look for the flag never has agents open a second Bruk. Without a
relay, a session given Bruk's tools starts without them, with a warning that subagents aren't
available, as it does on an agent that can't start stdio servers. The release workflow checks
that the packaged binary answers the flag as the relay (`scripts/check-mcp-relay.sh`). Tests give
agents the same relay built as an executable of its own (`factory-modules`' `bruk-mcp-relay`, and
the runner's and chat's copies), and the app flows' fake agents connect to the socket themselves.

The host answers every permission request for the server itself, and each agent's module gives it
the server the way the agent takes it (`factory_acp::bruk_mcp`). The measurements behind these
choices are in BRUK-109's spike document.

## Subagents

A step or chat whose Bruk agent declares subagents hands them work through Bruk's own MCP server
(BRUK-111, BRUK-112): `factory_modules::subagents::Subagents` gives the parent session a start
tool for each subagent and a shared wait tool, runs each child in a session of its own through the
host on a thread of its own, queues starts past the limit, and turns how each child ended into its
report. The caller's `SubagentLauncher` builds each child's session and hears what it does: the
runner's `ChildLauncher` for steps, and `factory-chat`'s own for chat turns. Each starts from its
parent's session request (agent, working directory, environment and secrets, redactor, network
policy) and applies the subagent's `SubagentContextSpec`: the step context, which chats compile
too, resolves each subagent's instructions, tool lists, mode (never wider than the step's or the
chat's) and MCP servers up front, and `ChildModels` picks each child's model. A child never gets
Bruk's tools, so there's one level only. How many run at once resolves in
`factory_config::subagents` through `SubagentSettings` (workflow, then project, then Preferences;
a chat has no workflow).

A chat's children report through its turn thread rather than straight to the chat, since a notice
or a question sent from a child's thread would land in the middle of a streaming reply block.

What people see of the children (BRUK-113) is Bruk's own record, not what the parent's agent shows
of its calls (Antigravity's finished call shows a summary its model wrote): `Subagents` tells the
launcher when a start call starts a child (`ChildChange::Delegated`, sent under its lock so nothing
of the child can come before it), what the child's session does, how it ended and how long it ran,
and what each wait returned. Both launchers hand all of it, as `ChildSignal`, to the thread that
shows the parent's turn, a step's included, which keeps it in order with the parent's own events
and leaves out the agent's own lines for Bruk's tools (`subagents::is_subagent_tool_call`). Each
child becomes a `factory_types::SubagentRun` entry where its start call was, holding its own
entries (`StepTranscriptEntry::Subagent` in a step's transcript, `ChatEntry::Subagent` in a
chat), and each wait a `SubagentWait` entry; later events update the run in place
(`RunnerEvent::Subagent*`, `ChatEvent::Subagent*`). So children's transcripts are saved with
their step's, in the run's view, and with the chat's transcript. A step's progress counts each
child's tokens and cost as it ends, until the step's own total replaces them.

Subagent definitions are checked (BRUK-114) by `BrukCatalog::subagent_problems`, given the agent
the parent runs on and the models each agent listed at its last check (`AgentModels`). The
catalog alone knows only an agent definition's own `provider:`, so its `validate` checks no
models, and the workflow editor's `validate_with_catalog`, which resolves each step's agent as a
run does, is where a model the step's agent doesn't offer shows; such warnings
(`ValidationReport::warnings`) leave the workflow valid. It also reports, for each step, what
`BrukCatalog::used_definition_problems` finds in the agents, skills and composites the step uses
(BRUK-142): `extends` conflicts, unknown skills, keys Bruk doesn't read, a composite's own
problems, and a file in `BrukCatalog::unloaded` that would have been what the step names. That
list, of what was left out of the catalog and why, is also what the Workflows page and Project
Settings › Workflows show. A workflow's `max_concurrent_subagents` is refused as its file is read,
so no workflow in a catalog has one below 1.

Children end before their parent: on Stop the runner or the chat turn closes the children (stops
them and waits) before it stops its own turn, and closes any still running once its turn is over;
the host cancels and closes sessions newest first when Bruk quits, since a child always opens after
its parent. Each agent's own subagents are turned off in `factory_acp::sandbox`, in every session.

## Workflow graphs

`factory-workflows/src/graph/` compiles a workflow, with the catalog its composites come from, into
a `WorkflowGraph` (BRUK-167). Each step is a node keyed by its `NodePath`, and so is the point
where a loop judges an attempt, at the loop's own path. Edges say how a run goes on from each:
next, approve (from a gate), loop back and loop exit (from a loop's check), and failure (BRUK-170:
where a step's failure, or a loop's once it runs out of attempts, goes: to the first step of the
nearest `on_failure:` handler outwards, on in the attempt of the loop it is directly in, or to the
run's failed end; a `fail` step has only a failure edge). Loops, composites and handlers are
regions; a composite's has a template scope of its own, what its steps' `inputs.` and `steps.`
read. A handler's region is at the path of what it handles, its steps beside that in the same
block, and directly in a loop its `then:` is always `continue`. A composite the catalog
doesn't have, or one that uses itself, stays a step, as the run view lists it. A composite is also
compiled on its own, for its own checks (`WorkflowGraph::compile_composite`).

The checks of a workflow's shape live there (`WorkflowGraph::problems`): composites that use
themselves, step ids that aren't identifiers or that two steps of one template scope share, steps
nothing leads to, and step outputs read where they give nothing or may give nothing, when the step
that gives one doesn't always run first (no way to the reader avoids it). The first three keep a
run from starting (`WorkflowGraph::refusal`); the others are warnings. The runner compiles its
workflow once, refuses it on one of those, and lists the steps the run plans to run from the
graph's straight-through walk (`WorkflowGraph::planned_steps`). `BrukCatalog::validate` and the
editor's `validate_with_catalog` report the problems of each workflow's graph, and of each
composite's.

The runner runs the graph (BRUK-169). A run's positions in it (`RunPosition`) stay on the run's
own thread: each is the node the run is at, the template scopes it renders with (the workflow's,
then one for each composite it is in) and the attempt of each loop it is in, with what that
attempt's steps gave. `factory-runner/src/scheduler.rs` is a pure function of those: `start` and
`resume` give the first steps to start, and `advance` takes a position and how its step ended
and gives the new positions and the steps to start, the loop attempts to begin on the way (a loop
waits its `wait_between` and discards its changes before each), or how the run ends. It follows
the edges: in and out of regions it opens and closes their scopes (a composite's inputs, its
outputs into the scope around it), at a loop's check it judges the attempt and goes back, on or
along the failure edge. A failure travels with the move until a handler takes it, which keeps it in
the position (`RunPosition::failures`) while its steps run and says why in the transcript; coming
out of a handler, `then: fail` sends it on outwards, and a handler step's own failure goes on with
both named. A failure that comes out of a composite or loop in an attempt is a failed step of the
attempt, and a failure no handler took ends the run with it. Stop and holds never come here. It has
its own tests, which run no step.

A parallel block (BRUK-175) compiles to a fork and a join at the block's path: the fork's edges
start each lane's first step, and a lane that ends parks as a position at the block's path with its
`lane_end` (`ok`, `failed` or `stopped`). `scheduler::settle` reads the parked positions: under
`join: all` with `cancel`, one failed lane stops the others, and under `join: first`, one ok lane
does; it drops the waiting starts of stopped lanes, and joins a block once every lane has ended,
merging the lanes' outputs and giving the block's `status` and `lanes`, then goes on or fails at
the join. It has no state of its own, so a held run's parked positions resume as they were.

The runner (`GraphRun` in `lib.rs`) starts each step it gives through the step code (`steps/`), on
a thread of its own inside `std::thread::scope`, up to the run's `parallel_steps` (the workflow's
`max_parallel_steps`, else the project's, else Preferences'); an approval gate takes no slot, and
waiting starts go in node order, which is lane order. Each running step gets a fork of the run's
`StepEnv` (secrets cache, redactor and usage), absorbed back when it ends, and its own
`RunControlHandle` (`for_step`), whose stop and cancel tokens chain to the run's, so a stopped
lane's step stops alone. Gates are kept by id (`ControlShared::gates`), steering can go to one
step (`push_steering_to`), and the secrets cache is cleared only once every running step is a gate.
The first ending wins by rank (Stopped, Failed, Held, Succeeded): a failure stops every running
step; a hold starts no new step and saves every position once the running steps end, gate answers given meanwhile going in `RunResume::gate_answers`. Shell and
module steps that say they don't write open a `ReadOnlyWindow` over the workspace
(`factory_modules::check_read_only`) that every step starting while it's open joins; it's checked
once none of them runs (a step waiting for a person at its own gate doesn't count), failing the
last to end with what changed and every step's name, or holding the run as Frozen when `HEAD`
moved. A hold calls `hold_step` on every running step: a wait for a person (an approval gate, an
agent step's start gate) ends at once with `HeldAtGate`, and the step is a position again. A
writing lane (`WorkflowGraph::writing_lanes`) gets a copy of the directory its block works in as
its first step starts (`lanes.rs`: a detached, unchecked-out worktree filled by `clonefile(2)`,
or checked out from the block's starting tree), its steps work there (`StepEnv::working_dir`,
`StepEnv::lane`), and `scheduler::settle` asks the runner to merge the kept lanes at the join
(`git merge-tree` on commits of the lanes' trees, applied with a two-way `read-tree` in a scratch
index). A conflict holds the run at the join (`RunPosition::conflict`, `RunExecutionState::MergeConflict`), unless the block has
`on_merge_conflict:` steps (BRUK-177): they compile to a `ConflictHandler` region in the block that
the join's `MergeConflict` edge leads to and whose exits lead back to the join, and their failures
are the block's. The join gives the block's `conflicts` and `conflicts.files` and moves on into
them carrying the conflict (`RunPosition::resolving`); coming back to the join along an edge gives
the position to the runner in `Schedule::checked`, which goes on after the block once no file holds
markers (`scheduler::past_conflict`), or holds the run there. The run's status goes through
`end_status`, and its view settles on what its steps do (`WorkflowRunViewData::settle_status`).

Before each step, the run holds for an agent or model that can't be reached only when a step it
will definitely reach uses it (`definite_agent_steps`): those on the straight-through walk from
the step (`WorkflowGraph::walk_from`), taking each step to succeed, each gate to be approved and
each loop to pass. An `on_failure:` handler's steps are off that walk until the run is in them, so
they count only once they start; before the first step, and for a workflow held back from new runs, the walk
starts at the graph's entry. A held run saves its positions in `RunResume`, and Resume and Retry
Step go on from them once `scheduler::resume` finds the workflow still has each one's step in the
same blocks; a run held by a Bruk that walked workflows saved none and can't go on.

A run that fails at a shell command, Open pull request or Comment on issue step
(`RetryableStep::of`) can run that step again (BRUK-250). The runner ends such a step with
`StepEnd::Retryable`, and the scheduler's `Failure` carries where it started (`Failure::retry`,
its row included) through the `on_failure:` handlers around it (`HandledFailure::retry`), so the
run still fails with `Ending::FailedAt` when a handler's own step fails after it; `then: continue`
drops it, as does a lane, a loop, a merge-conflict handler or a pick. The runner then sends
`RunFailedAtStep` with a `RunResume` of that one position (`RunResume::failed_step`), and the
store saves it with the failed run, in `hold_json` as a held run's record (`HeldRuns::failed`,
`list_retryable_workflow_runs`). Retry Step resumes the run from it, which runs the step again in
its row, with `RunStatusEvent::Retried` taking the run from Failed back to Running and its work
queue item back to In progress (`ProjectWorkQueue::retry_item_run`). Saving the run again clears
the record unless the run is held, so a run that fails again keeps one only when the runner sends a
new one.

A graph draws as a `WorkflowDiagram` (`WorkflowGraph::diagram`, BRUK-168): its steps in order, and
each loop and composite a block of its steps in a row, a branch a row for each case and a parallel
block one for each lane, drawn side by side, with its `on_merge_conflict:` steps under them, a loop's block with its attempts and when one passes, and each step and block with its
`on_failure:` handler (`DiagramHandler`): its steps, and whether the run goes on after them.
The runner sends the diagram with `RunStarted` and the run's view keeps it, so a run draws as its
workflow was when it started, after a restart too; a run saved before has none, and its view lists
its steps in a row. `WorkflowRunViewData::path_over_diagram` (`run_diagram.rs`) lays the run's
steps over the diagram: each step at its path's last run in the attempt its loop shows, a loop's
attempts split where its steps come again. The workflow editor lays out its spine from its
workflow's diagram too (`WorkflowEditorDocument::spine`).

## Windows

nsh shows only the windows an app declares. Bruk's root (`app_surface` in `factory-app`) renders
into a host that never shows and declares the main window, the menu bar popover, Preferences and
Licenses. The root outlives the windows, so the menus, the menu bar item, the watchers and what
runs as Bruk quits are registered there: what a window's content registers goes when it closes.

- The main window is declared first, as nsh gives the size, smallest size and restored place in
  `nsh.json` to the first window an app opens.
- Closing it quits Bruk, whatever else is open.
- Code outside it reaches it through `factory_store::main_window`, never nsh's `main_window`,
  which is the host: asking that to come forward or close does nothing.
- A shortcut bound in a window's content works only while that window is in front. The menus'
  shortcuts and the modules' commands' work in every window (`KeyScope::App`).

## Long text in views

nsh lays out as React Native does: a view in a row keeps the width its content asks for unless it's
told to shrink (`flex_shrink` is 0 by default), so `.truncate()` alone cuts nothing, and text
breaks lines only where Unicode allows a break. `factory-ui-kit`'s `long_text` holds what the views
share for text that can be longer than its room (BRUK-231): `TextInRow`, which makes a text shrink
before it wraps or is cut at its end or in its middle; `label_value_row`, the label and value rows
of inspectors and settings; `mono_block`, monospace lines that scroll sideways instead of
wrapping; and `wrapping_mono_block`, monospace lines that wrap and scroll sideways only to a run
too long to wrap, as a command's output, a license's text and a chat's tool details have, with
`paragraphs` to split a text for it. The app's headless tests check
such layouts with `Layout` (`factory-app/tests/common`): a view's edges, one view inside another,
a text that wraps, keeps to one line, shows each of its lines whole or is cut with an ellipsis, and
a block that scrolls sideways to a view.

## Work in flight

Each Bruk keeps an account of its work in flight (`factory-store/src/in_flight.rs`, BRUK-254):
every piece of work off the UI thread that ends by changing what the window shows, by a label that
says what it is and what it does (`run #2 (Slow): saving its end`), and whether it is busy or
parked. The account is one of the Bruk's nsh globals (`work_in_flight`), so the apps tests open
side by side in one process each keep their own. What goes in it:

- a background job (`run_in_background`, `run_job`), until its answer has been applied;
- what a worker hands the UI thread through `thread_channel` or `forward_to_ui`, from when it is
  sent until it has been applied (its `Landing` is dropped);
- a run, from its start until its end has been saved and applied and its worktree has gone
  (`runs/work.rs`), Retry Step's included, and a chat turn until its end has been applied
  (`chats/work.rs`);
- each burst of a run's history and each chat save, until written;
- the module host starting, installs and sign-ins followed on an agent's page, an update's
  download, and the cleanups of a stopped held run.

Work is busy while it does something that ends by itself and then changes the window: a job
running, events on their way, a run starting or going between its steps, a write. It is parked
while it waits on something outside the app: a step's process or agent, a gate or a question
waiting for a person, a loop waiting between its attempts, a sign-in waiting for the browser, a
test's fake holding its call. Once that wait ends, the work is busy until what it led to has been
applied: a gate or a question a person answered keeps its run or turn busy until the runner or the
agent goes on, and a stopped run or turn stays busy until its end has landed. The app is idle when
nothing is busy.

Bruk sees a run only through its events, so `RunWork` follows them: a step runs from
`StepStarted` until `StepFinished` or a final status, and gates and questions are known by id. The
moment a step's process ends counts as when its next event reaches the thread that forwards the
run's events; between the two, nothing is busy. A wait outside the app parks the work of the
thread it runs on: that thread entered the work (`factory_types::outside::ThreadWork`), a thread
started for the work carries it along (the module host's status check does), and
`factory_store::wait_outside` parks it for as long as the wait lasts.

`WorkInFlight::wait_until_idle` waits until nothing is busy, or says what still was when its time
ran out. The UI tests wait for it before each step ([Building](building.md#tests)).

## App events

Each Bruk says what it applied as an `AppEvent` (`factory-store/src/events.rs`, BRUK-255), to
any number of subscribers (`app_events`, one of the Bruk's nsh globals, as its work in flight is):
a run's record saved with the status `RunExecutionState::after` left it in, the module host
started, the names modules give their agents kept, an agent's check landed, an issue's label changed
through its source, a chat turn's end applied, Preferences saved, a module's view drawn. It is the
store's account of what it applied, not the runner's: what a run reported is its `RunnerEvent`s and
its saved history. Each event is published on the UI thread during the change it names, so a
subscriber off that thread that has it needs only the engine to finish what it was running for the
window to show the change. Subscribers are called in the middle of that change, so they only keep
or pass on what they are given. The UI tests wait on them through an `EventFeed`, which keeps each
event from the moment the app starts ([Building](building.md#tests)).

## Boundaries

- `factory-module-api` depends on no other `factory-*` crate.
- `factory-acp` and the module crates (`factory-module-*`) depend only on `factory-module-api` (and
  `factory-acp`), as a module from outside Bruk would.
- `scripts/check-module-boundaries.py` enforces both in CI.

## Data

All state lives in the Bruk folder: `bruk.db` (SQLite) beside the projects Bruk cloned, run and chat
worktrees, and each module's folders. The user-facing description is in
[the manual](../man/projects/README.md).

### Resetting Bruk

Settings › Advanced › Reset Bruk… (`factory-store/src/reset.rs`, BRUK-267) deletes all of it but
people's work. Its order is what keeps it safe to stop halfway and run again:

- Keychain items are named after the database's instance id, so the database goes last of all, and
  stays if any item couldn't be deleted.
- The window has no Bruk folder open while files are deleted, and nothing is deleted until the work
  in flight has ended, so nothing writes to what is going.
- Every connection to `bruk.db` is closed before its files are deleted, the module host's own
  included (`SettingsBackend::close`): the last one to close deletes the `-wal` and `-shm` files by
  name, which would be the new database's.
- Agents keep logins where Bruk's deletion doesn't reach (Claude Code in a Keychain item named after
  its config folder), so the host signs out those only Bruk has while their modules still run.

`factory-config/src/reset.rs` deletes only the paths Bruk makes, never follows a link, and leaves any
folder with a `.git` in `runs/` and `chats/`. State kept outside `AppState`, in a global of its own,
needs clearing in `forget_what_outlives_the_folder`.

### A run's history

Each run keeps every event it reported, in order, in `run_events` (BRUK-165), beside the view saved
with its record in `workflow_runs.view_json`. The store saves each burst of a run's events as it
receives them (`factory-store/src/runs/history.rs`), up to the run's end, on a thread of its own so
that writing them never holds up the UI, numbered from 1 and timed as received. An end the runner
never sent goes in too: Bruk quitting during a run, and Stop Run on a held run, each give it one.
The events are redacted already, as the run's view is: the runner redacts them before it sends
them.

`factory_runner::run_view_from_history` folds a run's events with
`apply_runner_event_to_view_data`, from the view a run starts with, and gives its saved view. Only
what the run view does on its own, rather than through an event, is left out: steering in the run
header changes its view at once, before the run's own events say so. Approve there only answers
the run's gate, and its view follows the run's events from there, as it does when the gate is
approved in the Inbox.

The history keeps every event in full, transcripts and subagents' transcripts included, with one
exception: a `DiffUpdated` is saved with each file's path and how many lines it gained and lost,
without what changed in it (`RunnerEvent::for_history`). A run sends its whole diff again each time
it changes, as an agent edits files and after each step, so its diff is the one part of the
history that would grow with every change, and each copy is out of date by the next. `view_json` keeps the latest diff in full, and any
diff can be worked out again from the run's worktree and its diff base (`RunDiffBase`).

A run's history goes with its record, when its project is removed (`run_events` cascades from
`projects`, as `workflow_runs` does). Run cleanup's startup sweep of old run folders takes the
history of a run among them that has no record: one that never ended, as when Bruk stopped during
it without quitting.

### A run's status

A run's status (`RunExecutionState`) changes only through `RunExecutionState::after`
(`factory-workflows/src/run_status.rs`, BRUK-166), which takes the state a run is in and what
happened to it (`RunStatusEvent`) and gives the state it goes to, or refuses a change that makes no
sense. A run that succeeded takes nothing, and a failed one only Retry Step (`Retried`); a stopped one takes only the end its runner
reports, since the run view stops a run at once and its runner may have ended otherwise before it
saw the stop; a held one only goes on, starts, stops or is held another way. The runner works out
how a run ended through it. The fold of a run's events, the ends the store gives a run Bruk quits
during and a held run Stop Run ends included, the run view's Pause, Stop and Approve, and the
store's Resume change a run's view through `WorkflowRunViewData::change_status`. `RunExecutionState::change` logs each change, and each
change it refuses as a warning.
