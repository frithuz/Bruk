# What Bruk does for every module

Bruk applies the same rules to built-in and local modules when they use
[host services](host-services.md) or submit agent permission requests. **A local module
runs with the user's operating system privileges.** It can open files, use the network
and start programs independently. Bruk's checks apply only to work it handles. Review
[the program and its requested access](managing.md#installing-a-local-module) before approval.

- **Views.** Bruk checks every document a module draws before showing it, removes live secrets
  from it, and shows it in a card (or a sidebar group) with the module's badge, wherever the module
  puts it: a status bar popover, the sidebar, the run view's tabs or the step inspector. A view
  that fails shows its error in that card, never taking anything else in the window with it. A
  control's action reaches the module only when the view people saw showed that control, enabled,
  with a value that fits it.

- **Redaction.** Bruk removes secret values from every event, tool input and output, diff, warning,
  error and log line a module sends, and from a workflow step's log, summary and outputs (with the
  run's secrets live while the step runs), keeping separate streaming redactors for messages and
  thoughts. From what a module logs, posts, returns as an error, says in a command message, draws
  in a view or returns from a step, it also removes the credentials no module should get (the
  `GH_TOKEN` and `OP_*` values in Bruk's environment, which built-in modules could read, since they
  run in Bruk's process) and every app secret Bruk has read since it started: those from Settings ›
  Secrets, its credentials, the pull-request token and a project's secrets, each from the moment
  Bruk reads it, for whatever reason, until it quits, even once the secret changes or goes, since a
  module may already have it. Nothing is read for this: no Keychain read or secret manager lookup
  happens because of it. A stream is flushed only at its own boundary (`MessageBoundary`,
  `ThoughtBoundary`) and when the turn ends; usage, tool calls, plans and other metadata never flush it, so a secret split
  across chunks never shows. Bruk stores the redacted reply, not the chunks joined together. Text
  sent outside a turn, like a reopened session's replayed history, is closed off once the session
  has opened and before each turn, so it shows right away and is never stored as part of a turn's
  reply.
- **Agent permission policy.** When an agent asks to use a tool, Bruk checks the session's
  `SandboxMode`, its tool lists and the project's network policy. It can only answer
  "allow once" or "reject once".

  | Mode | Allowed | Asked about | Refused |
  |---|---|---|---|
  | Read-only | reads, searches, fetches, other tools, the tools of the MCP servers the session started | — | edits, deletes, moves, commands, `network_host` requests, `escapes_sandbox` requests, the tools of MCP servers the session didn't start |
  | Workspace write | the above, edits inside the working directory, sandboxed commands, `network_host` requests for the project's trusted hosts | other `network_host` requests, `escapes_sandbox` requests and edits in the agent's `protected_folders`, when the project says to ask | edits elsewhere (or that name no file), those requests and edits when it doesn't (the default), the tools of MCP servers the session didn't start |
  | Full access | everything else | edits in the agent's `protected_folders`, when the project says to ask | those edits when it doesn't (the default), the tools of MCP servers the session didn't start |

  A question goes to the Inbox for a workflow step and into the chat for a chat turn, and
  `request_permission` blocks until someone answers it, its wait runs out (it's then refused), or
  the turn is stopped (it's then cancelled). People can only allow it once or deny it: Bruk never
  offers or picks the agent's "always" options, and doesn't ask about a request whose agent offers
  only those. Each question has an id of its own, and an answer for one that no longer waits is
  ignored. A module's part is only to fill in `network_host`, `escapes_sandbox`, `tool_name`,
  `mcp_server` and `mcp_server_unknown`.

  A request that names an MCP server (`mcp_server`) or an MCP tool (a `tool_name` of
  `mcp__<server>__<tool>`) is an MCP call, whatever its `kind` (Codex asks about one with an
  `execute` request): never an edit, a command or a sandbox escape, so neither the mode's rules for
  those nor the network policy apply, and nobody is asked. In every mode it's allowed when the
  session started its server and the tool lists allow the call, and refused otherwise. The lists
  check it by its tool when it names one, and by its server when it names only that: allowed when
  they allow every tool of the server, and refused when they allow only some of them. An edit,
  delete or move inside one of the agent's `protected_folders` (Codex's `.codex`, `.agents` and
  `.git`) isn't approved as one elsewhere in the working directory would be: in workspace write and
  full access it's asked about when the project's setting for sandbox escapes says to ask, and
  refused otherwise.

  Every mode refuses `ToolKind::SwitchMode`, an MCP call whose server the module couldn't tell
  (`mcp_server_unknown`), and whatever the tool lists rule out; the tools of an
  MCP server the agent's or step's `mcp:` list names count as allowed, so only a deny rule keeps
  them out. A call to a tool of Bruk's own MCP server (`bruk`), in a session Bruk serves it to, is
  allowed in every mode before any of this, and nobody is asked. Every command of an agent whose
  module leaves `supports_command_sandbox` off counts as a sandbox escape, but an MCP call never
  does. Each refusal shows in the transcript as a `Warning` event. For agents with
  `refusal_cancels_turn`, a turn that a refusal ended (rather than Stop) is followed by a prompt
  telling the agent to carry on without it, up to three times before the step fails. For agents
  that don't enforce read-only, a read-only
  session whose working directory people or other sessions may work in meanwhile opens in a
  throwaway copy of it (below). For a session with an isolated worktree to itself, the host notes
  the repository's state when the session opens. It also records the state of each file when a tool
  call first names it in the locations or diffs of `ToolCall`, `ToolCallUpdate` or `PermissionRequest`.
  After every turn, however it ended, it undoes commits made on top of
  where the session started on the branch it started on, puts back what changed (keeping any
  uncommitted work that was there before, and covering named files git ignores or outside the
  repository), and fails the step, saying what it put back in the transcript or the chat. Name
  every file a tool call writes in its locations or diffs, and send the call before the tool runs: a file no call names is only checked
  when git sees it. Another branch checked out, or the branch's history rewritten, isn't undone: the
  runner holds the run at that step. A read-only
  session on such an agent opens in a throwaway copy for a chat in someone's checkout, a step of
  a run without worktrees, a step in a parallel read-only lane, or any subagent. The runner sets
  `SessionRequest::shared_working_dir` for the parallel lane even when the run uses an isolated
  worktree. The copy is a detached worktree with the uncommitted and untracked changes copied in,
  but not ignored files, and each checked-out submodule as a detached
  worktree of the submodule at its checked-out commit, with its changes, made without the network.
  Its `SessionStartRequest::working_dir` is the copy's, and `SessionStartRequest::is_throwaway_copy`
  says so: keep nothing about that folder past the session, such as an entry in a list of trusted
  folders. The host makes the copy as the session opens (a session it can't make one for doesn't
  open, saying why), doesn't check it, and removes it once the session has closed, or as the host
  shuts down, waiting a few seconds at most. What's left of copies when a Bruk that has ended didn't
  get to remove them goes, with git's records of their worktrees, as the next host starts. The paths
  in what the session is asked name the copy's, and those in its events, reply, errors and questions
  the working directory's.
- **Workspaces.** Before the agent starts in a git working directory, a worktree or someone's own
  checkout alike, the paths in `WorkspaceSideEffects::git_exclude_paths` are added to git's
  exclude file, which a repository shares with its worktrees, each once, under a comment saying
  Bruk added it, which agent writes it and why (its `reason`). Entries Bruk wrote before it said
  why get their comment, and the old header above them goes. A session doesn't open where the
  repository tracks a file at one of those paths, which the agent would overwrite, and says why
  (`HostError::Workspace`). In someone's own checkout, and in a folder without git, the host
  deletes those files, and the folders that leaves empty, once the last open session that writes
  them there has closed: sessions of steps, chats and subagents can share a folder.
- **Sessions.** The host fills in the MCP servers' `${VAR}`s from the session's environment and
  leaves out, each with a warning, servers the agent can't start, a server named `bruk` (the name of
  Bruk's own) or one whose tools agents would take for its tools (`bruk__db`, `bruk_`), and in a
  read-only session the servers neither the agent nor the step names. It also warns about each
  server the agent or step names that a deny rule in the agent's tool lists kept out, naming the
  rule. A session Bruk gives tools of its own (subagents' start and wait tools) gets Bruk's own MCP
  server (see [Bruk's own MCP server](agent-providers/sessions.md#bruks-own-mcp-server)), or starts
  without those tools, with a warning that subagents aren't available, when the agent can't start
  stdio servers or Bruk has no relay to give it. Model, effort and other
  options a step or chat doesn't set come from the agent's settings page, project values over global
  ones. An effort the page's `reasoning_effort` choice doesn't offer moves to the nearest level it
  does, with a warning. Stop calls `AgentSession::cancel`, and if the turn hasn't ended after a
  grace period (5 s), the host stops every process started through Bruk with the session's
  environment; closing a session stops them too. A turn that sends no event other than a `Usage`
  report for the project's step timeout, not counting the time a permission question waits for a
  person nor, for up to twice the timeout, the time one of its tool calls runs (from
  `ToolCallStarted` to the `ToolCallUpdated` that says it completed or failed), with the events of
  its subagents' sessions counting as its own, and without those about its calls of Bruk's own
  tools, nor, while its subagents run, anything but its other tool calls and questions (an agent
  that only waits for its subagents isn't working, whatever it writes between waits), is cancelled
  the same way, grace period and all. Send
  events as the turn goes, and end a cancelled turn promptly with `StopReason::Cancelled` and what
  it used.
- **Managed processes.** Bruk starts a local module in its own process group and session
  with only `MINIMAL_ENV_VARS`. It supervises that process separately from children launched
  through `ctx.process()`. Each such child has its own group and session. Bruk stops it at its
  deadline, on cancellation or when Bruk quits. The child gets `MINIMAL_ENV_VARS` and the
  module's own variables. With `ProcessEnvMode::Session` it also gets the project's variables,
  its "Agent and steps" secrets and `SSH_AUTH_SOCK`. Projects can inherit the login shell's
  `PATH` unless the project or module sets its own. Bruk strips `GH_TOKEN`, `OP_*` and
  secrets the project excludes. It keeps `HOME` set to the user's real home folder so agents
  can find their Keychain items.
- **Storage and network.** Folders are canonical paths (agents compare them literally). Every
  redirect's host is checked against the manifest, credentials don't follow a redirect to another
  host, and downloads land only after their size and checksum match.
- **Capabilities.** Bruk checks [access](manifest.md) against the calling module's current
  declaration and, for local modules, this profile's approval. Reading a picked secret also
  requires a [selection for that module and scope](managing.md#settings). A credential
  reference in a repository file grants no access.
- **Menus and shortcuts.** A module's menu items go only in the *From modules* groups of the
  `View`, `Project`, `Workflow` and `Run` menus, and its commands never get a shortcut Bruk
  uses. Everything a module adds to the window carries its badge or names it.

## Agent sessions in runs and chats

Every agent runs through its module. The runner opens one session per workflow step: the step's
working directory, sandbox mode and instructions (in `system_instructions`; the prompt is the step's
task), `include_repo_instructions` from the agent definition, and the project's MCP servers that the
agent's and the step's `mcp:` lists name (every enabled one when neither names any), less those the
agent's tool allow list doesn't mention and nothing names. It cancels the turn on Stop, sends
steering notes with `AgentSession::steer` when `supports_steering` is set (and into the next step's
prompt otherwise), shows `Warning` events, finished tool calls and their diffs in the step's
transcript, and counts the turn's `UsageReport`, follow-up prompts after a refusal included, as the
step's tokens and cost, keeping `cost_is_estimate`; a report with no cost counts its tokens and no
cost, since the host keeps no price list. When the step's agent declares subagents, each runs in a
child session of its own on the same agent, never in a wider mode than the step's, and Stop ends
them before the step's own turn.
After a step that can write (workspace write or full access), however its turn ended, the runner
compares the agents' settings, hooks and rules at the top of its working directory with what they
were before it, including its subagents' changes. A detected change or a settings folder newly
over the 20,000-file scan limit holds the run before its next agent step until someone selects
Keep or Undo (`RunState::SettingsChanged`). A chat's next message waits the same way.
The host skips `.claude/worktrees/` and reports a pre-existing scan limit as a warning.
Report a server that fails to start with `McpServerStatus` (or `AgentError::McpServerFailed`): a
server the step names, or one with `blocks_session`, stops the step's turn (or keeps it from being
prompted), and the step waits for the user, who can start it again in a new session without that
server (Start Without It), or, when there are several, without one of them (Start Without '…', a
button for each) or all of them (Start Without All of Them), or stop the run (Stop Run); the step's
subagents leave out the servers it was started again without too. A session that timed out while
opening (`AgentError::Timeout`), whatever its MCP servers were doing, waits for the user to try
again (Try Again). A step whose turn the host cancelled for going quiet shows
as timed out and holds its run at that step, to run it again in a new session (Retry Step) or stop.
A step whose session or turn fails with `AgentError::AuthRequired` shows as needing sign-in and
holds its run at that step the same way, and Bruk checks the agent again at once; so does a step
one of whose subagents' sessions or turns fails with it, which also stops the step's other
subagents and its own turn. The tokens of every session the step opened count toward it.

Chats work the same way, one session per message: a new session for a chat's first message, and
after that the chat's own session reopened with `resume_session_id` and `replay_history: false`, so
keep sessions loadable (`supports_session_load`) and apply `model`, `reasoning_effort` and the
sandbox mode again on every reopen. The prompt is the user's message with every attachment listed by
path, then one part for each attachment: `PromptContent::Image` for an image up to 3.75 MB when
`prompt.images` is set, `PromptContent::EmbeddedResource` with a text file's contents (up to 64 KB,
under its `file_uri`) when `prompt.embedded_resources` is set, and `PromptContent::File` for
anything else; the attachments folder comes in `additional_dirs` when
`prompt.additional_directories` is set. Messages the user sends while a reply runs go to
`AgentSession::steer` when `supports_steering` is set, and otherwise make the chat's next message.
The chat's context window comes from your `UsageReport`s (`context_used_tokens` and
`context_window_tokens`, during the turn or at its end), and its tokens, cost and `cost_is_estimate`
from the turn's usage, with what a `UsageScope::AfterTurn` report sent before the session closes
adds, so report them when `supports_context_window` and `supports_cost_reporting` say you do. A
turn with tokens but no cost counts its tokens, and the chat's cost then says it covers only the
replies that reported one. Message and thought boundaries decide where the chat's transcript starts a new
reply or reasoning block. Tool call ids need only be unique within a turn: the chat matches a call's updates
within the turn that started it. An MCP server that stops a chat's turn fails it with a banner
offering Start Without It, which leaves the server out of that chat's later sessions and sends the
message again, and Start Without All of Them when several stopped it; one that failed without
stopping the reply gets Leave It Out, which only leaves it out of later sessions. A turn whose
session timed out while opening fails with Try Again, which sends the message again. A turn the
host cancelled for going quiet fails saying how long the agent sent nothing, naming the subagents
it was waiting for when they had gone quiet too. A turn whose session or turn fails with
`AgentError::AuthRequired`, or one of whose subagents' sessions or turns does (which also stops its
other subagents and the turn), fails and freezes the chat as needing sign-in, and Bruk checks the
agent again at once.
