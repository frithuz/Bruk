# Architecture

Bruk is a Rust workspace of crates under `crates/`, built into one macOS app with
[Native Shell](https://nsh.dev) (`nsh.json` is its manifest).

## Layers

- **App**: `factory-desktop` is the binary and the workspace's default member; it starts
  `factory-app`, the AppKit application, with its fonts, icon and build flags. `factory-store` holds
  the app's state, and the views are `factory-ui-kit`, `factory-ui-common` (which also draws modules'
  settings and views), `factory-ui-chat`, `factory-ui-projects`, `factory-ui-workflows`,
  `factory-ui-ops` and `factory-ui-preferences`.
- **Domain**: `factory-types`, `factory-config` (the Bruk folder), `factory-secrets`,
  `factory-tokens` (local token estimates with `o200k_base`),
  `factory-workflows` (definitions and planning), `factory-workflow-runtime` (execution and
  recovery), `factory-runner-api` (run requests, controls and events), `factory-runner`
  (runs steps), `factory-chat`,
  `factory-storage` (SQLite persistence), `factory-github` and `factory-machines`. None of them
  depends on the UI or AppKit, so they build and test on Linux too. `factory-core` re-exports them
  under one name for the app's headless UI tests.
- **Modules**: `factory-module-api` is the API a module implements, `factory-modules` is the host
  that loads modules and gives them host services, and `factory-acp` is the shared Agent Client
  Protocol client the agent modules use. Built-in modules include `factory-module-claude`,
  `-codex`, `-antigravity`, `-github`, `-itsaplan` and `-openrouter`.
  `factory-secrets` supplies the built-in Keychain module.
- **Support**: build flags (`factory-flags`), system logging (`factory-logging`), self-update
  (`factory-updater`), fonts (`factory-fonts`) and the licenses of what Bruk ships
  (`factory-licenses`). `factory-nsh-runners` holds no code and is never
  built: it locks the crates of the workspace nsh builds the app through, so pnpm vendors them
  (see [Building](building.md)).

## Secret providers

`factory-secrets` resolves profile-local bindings using a registry supplied by
`factory-modules`. The registry holds weak references to the module handlers
so a resolver cannot keep a provider running. Each handle identifies one live
registration. Account changes and disconnects retire it so a
late result cannot be used under a new account. The host checks picker grants on
both sides of a provider read. Module-private sign-in credentials and audit storage
use the profile's OS store directly so a provider can sign in before it is available.

`factory-storage` records a mutation ID before a write. An interrupted call can have
committed remotely, so recovery checks the same operation at the original store.
Only confirmation of a create supplies the managed reference. Linking a field
independently never confers ownership. Field references and stable parent item IDs
serve different purposes. Reads target the field, while delete checks cover the
whole item across this profile's bindings.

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
  themes of two-face, whose licenses it keeps in `generated/acknowledgements_full.bin`, and the
  encoder and vocabularies of OpenAI's tiktoken in tiktoken-rs, which ships no license, so theirs is
  in `build/tiktoken-LICENSE.txt`.

Bruk › Licenses… shows the notices and offers the build's SBOM as CycloneDX or SPDX JSON.
Both entry points handle `<binary> license` and `<binary> sbom` before opening a profile or
checking the relay's flag (see below). They handle `<binary> upgrade` there too, which updates a
closed Release app on macOS.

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

Both compiled-in providers and separately installed native programs register through the
same module host. The runner and chat resolve the current profile's host when they reach
an agent, so work queued during startup or a profile change waits for the right providers.
The host checks capabilities, supplies managed processes and credentials, masks known
secrets and applies project policy to agent tool requests.

The host keeps the static package inventory separate from live contributions. Approval
belongs to a module ID in one profile. A process has to repeat the reviewed declaration
before it can use services or publish handlers. Handles expire with the connection. A
restart restores availability and leaves the workflow journal responsible for uncertain
writes. Native programs run with the user's OS privileges and can bypass host services.

## One change at a time to a repository's worktrees

Throwaway copies, runs' and chats' worktrees, and their cleanup add, remove and prune worktrees of
the same repositories from many threads, and git fails when two of those, or a branch deletion,
meet in one repository's `.git/worktrees/`. So all of them go through `factory_modules::worktrees`,
which keeps a lock per repository (keyed by its common git dir) for the whole process, and holds
it only for the change itself, whose git calls are time-limited. A worktree is registered under the
lock with `--no-checkout`, then checked out and its `post-checkout` hook run without it, so a slow
checkout, Git LFS download or hook never holds up a subagent's copy (BRUK-190).

## Offline manual and MCP help

Both entry points handle `Bruk mcp` before app startup. The `bruk-help` process runs a
stdio server in `factory-mcp` independently of Bruk's private session relay. It uses the
workflow compiler and machine with offline descriptors and synthetic outcomes. It has
no worker or module host. The launcher registers additional tools only for explicitly
granted saved data or a pinned checkout. Each saved query uses a fresh read-only
transaction independent of setup, migrations and recovery.

`factory-manual` embeds the public `man/` pages at build time and owns their directory,
links, sections, source ranges and search ranking. A citation identifies a page and
heading in that catalog. Pagination and transport belong to its callers.

The Documentation window in `factory-app` reads this catalog in process, including during
first-launch setup. It only renders the selected page. Each heading owns its text up to
the next heading, so nested sections appear once and each heading has its own scroll target.
The window keeps searches and reading positions in memory for the life of the app.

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
that the packaged binary answers the flag as the relay (`bash scripts/bundle.sh relay`). Tests give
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

Subagent checks depend on the resolved agent and the models currently offered by its provider.
The catalog supplies definition diagnostics. The host rechecks availability when an agent is
about to run, including when a previously suspended invocation resumes.

Children end before their parent: on Stop the runner or the chat turn closes the children (stops
them and waits) before it stops its own turn, and closes any still running once its turn is over;
the host cancels and closes sessions newest first when Bruk quits, since a child always opens after
its parent. Each agent's own subagents are turned off in `factory_acp::sandbox`, in every session.

## Workflow statecharts

`factory-workflows::chart` reads one supported XState MachineJSON document from YAML for either
a workflow or a composite. The source and its ranges live alongside the machine so a visual edit
can patch just the affected ranges and reject a stale write. Comments and object descriptions
stay out of execution and its digest. Open data maps reserve a separate spelling for notes so
a provider's `description` argument remains data.

The catalog resolves layers and the registry binds names to typed operations. Validation,
the editor and the host share descriptors, including enabled modules' ports and capabilities.
The projection describes state paths, ordered transitions and invocation sites for diagnostics,
cycle and parallel ownership checks, agent preflight and diagrams. It never chooses a transition.
The registry compiles the supported named actions, guards, delays and input expressions on
demand. The pure evaluator has per-expression and aggregate budgets.

`factory-workflows` keeps the `xmachines-runtime` adapter with the compiler and validator.
`Frozen::planned_work` finds work common to successful paths through a frozen definition.
`factory-workflow-runtime` owns each run's mutable machine and any child machines. For live
preflight, `Execution::planned_work` supplies the active states of each frame to the same query
and adds any pending operations the query missed.

Each scope sees its inputs, latest named results, context and current event.
Each parallel region starts from shared data
and sees its own writes until the join. A child receives explicitly bound arguments and
publishes only declared outputs. State paths distinguish nested sites, stable invocation IDs
address results and attempt IDs distinguish visits. Restoring preserves pending IDs. Reissuing
work after a rewind allocates fresh IDs. The event history retains every visit.

The runner's chart driver services pending work within the run's concurrency limit. It owns
checkouts, isolated lane copies, agents, commands, gates, Git, module calls, cancellation and
redaction. A nonzero exit or a negative answer is completed data. Execution errors, time events
and completed results go back to the interpreter. Leaving a state withdraws its outstanding
requests. Operational holds, pause and Stop are host controls. Manual retry restores an eligible
checkpoint with a fresh identity. Ordinary retry decisions, backoff and exhaustion are authored
states and transitions.

### Checkpoints and recovery

Launch freezes the root and its resolved composite closure. Credentials, permissions, agents and
enabled operations remain live dependencies. The store constructs the same runner request for
manual and intake launches and rebuilds live dependencies around the saved definitions on resume.

The journal records the checkpoint, outstanding requests and host state. Each dispatch gets an
operation ID before its effect starts. The SQLite journal store commits the new revision and
ordered history together. Revision checks reject stale writers. A callback must still match a
pending attempt. Retry cannot make an earlier result current again.

Startup identifies interrupted runs without starting work. Operator review may invoke a
read-only verifier for an outstanding operation. Only evidence for that exact attempt can
restore its complete result or execution error, or establish that dispatch never happened.
Otherwise the outcome remains unknown until a separately confirmed retry or Stop. Continuing
applies recorded outcomes through the same interpreter. An explicit Stop is terminal. There is
no importer for old workflow files or position-based checkpoints.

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
such layouts with `Layout` (`factory-app/tests/flows/common`): a view's edges, one view inside another,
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

- `factory-app` brings together Workspace and chat (`factory-ui-chat`), Project Settings and
  Work Queue (`factory-ui-projects`), and workflows and run history (`factory-ui-workflows`).
  They share review controls, the run form and status colors through `factory-ui-common`.
  The editor owns its diagram. The run page draws its route from the frozen definition and
  recorded transitions.
- The store and views depend on `factory-runner-api` so Cargo can reuse them when a worker
  changes. `factory-app` supplies `factory_runner::LocalRunner` when it initializes each store,
  including headless ones. The store keeps it in that app's nsh runtime and passes it to
  background jobs for recovery and lane cleanup. The runner owns dispatch, worker coordination,
  provider checks and lane operations.
- Chat uses the catalog, agent definitions and step context from `factory-workflows`. Both
  crates stay cached when `factory-workflow-runtime` changes. The runner API carries checkpoints
  and journals, storage commits journals, and the store reads them for startup and recovery.
  Those dependencies still carry runtime changes through the store to its views.
- `factory-module-api` depends on no other `factory-*` crate.
- Among Bruk crates, `factory-acp` and `factory-module-protocol` can depend only on the API.
  The SDK can use the API and protocol. Built-in modules can use the API and `factory-acp`.
  CI enforces these boundaries with `pnpm lint:modules` across all targets and dependency kinds.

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

The store maintains one ordered `run_events` history beside the saved view in
`workflow_runs.view_json`. The runner redacts events before publication. Events recorded at
journal boundaries share the durable checkpoint transaction. A quit or crash can interrupt a
run while leaving a usable checkpoint. Stopping a held run ends it explicitly.

The live receiver and `factory_runner_api::run_view_from_history` apply the same events.
`factory_workflows::run_description::Description` groups visits by full invocation path,
distinguishes tries by attempt ID and indexes transcript entries by their own IDs. Story,
Route map, Timeline, Activity and Changes share those identities. A row number alone cannot
identify a retry. Session navigation in `factory-store` keeps a selected try independent of
the running step, the steering recipient and the operator’s last choice of main view.

The interpreter records the edges it took in each frame of the frozen workflow. The description
uses that record to explain a route and the frozen graph to show possible next steps. Authored
phrases travel with the diagram and stay outside the execution digest. Missing evidence in older
runs stays unknown. A clock segment ends on pause or interruption, so a restart cannot turn time
away into work. Historical ranges use completed, timed tries of the same path and kind in other
finished runs of the same workflow and project.

A review binds a project, run, gate occurrence, checkout snapshot and required file versions.
The Inbox and run page submit through `factory_store::review`. The runner or held checkpoint
accepts a single answer. Resume and recovery recheck approval and custom choices against the
original versions before using a deferred answer. Opening a newer diff cannot replace a missing
original. A standard request for changes remains available when verification fails. Only the
shipped Local feature manual editing step accepts a changed checkout for reinspection. Its
policy comes from the frozen execution digest and invocation path. Required file checks still
apply.

### Output and retention

Run events keep previews and the redacted patches for reviews and the final diff. The changing
legacy diff events keep only paths and counts in history. The runner redacts each tool stream
across writes before publishing or saving any part. Full results and reported edits live in
private files outside the checkout. SQLite indexes their chunks by run, entry, stream and
generation. Receipt order is independent of the order in which the streaming redactor releases
safe chunks. A quiet pipe cannot delay saves from a busy one. The journal confirms the expected
chunk count and completion state. Activity pages through the bytes on demand and distinguishes
a partial save from expiry or a read error.

Slow writes block the producer. A failed write stops new dispatches while running work drains.
The runner keeps a bounded queue of unsaved chunks, records any loss and checkpoints the pause
with completed work. Resume retries storage. If the checkpoint itself failed, recovery must
resolve outstanding effects before the run can continue.

Log retention counts from success, failure or Stop, including failures eligible for Retry Step.
Recovery restores elapsed time from the checkpoint. For expiry it uses the recorded end time
or the receipt of an older finish event. An unknown end date cannot trigger automatic expiry.
Live, held, paused and interrupted runs keep their results. Manual cleanup rechecks eligibility
before removal. Both policies preserve previews, history, reviews and the final diff. Deleting
a run retires its number and retains aggregate usage. Run deletion, project removal and reset
remove the associated output. A durable removal queue lets the next open finish interrupted
file cleanup.

### A run's status

`RunExecutionState` describes the public lifecycle. The view folds events through
`WorkflowRunViewData::change_status`. Failed, held and interrupted runs offer distinct
actions. This lifecycle controls what the operator can request. The machine still decides
which workflow state follows a result.
