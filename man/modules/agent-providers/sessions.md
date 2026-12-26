# Agent sessions

Keep the [account](README.md#account-lifecycle) from `ctx.account()` with the session,
including when loading saved history. Resume an ID only inside that account's home.
A missing login or transcript must never send the prompt through a different account.
Subagents inherit the parent session's selection and automatic-start restrictions.

`open_session` starts a session for a workflow step or a chat turn, or loads an earlier one when
`resume_session_id` is set. The `SessionStartRequest` has everything the agent needs: the working
directory and any extra readable folders, whether that directory is a worktree Bruk made, the
`SandboxMode`, the Bruk agent's instructions, the model and reasoning effort, the MCP servers to
start (already chosen and with every `${VAR}` filled in, so treat them as secret: their `Debug`
output hides values), Bruk's
own MCP server when Bruk gives the session tools of its own (`bruk_mcp_server`, see below), the
Bruk agent's tool lists (`tool_policy`, see below), and the session's `SessionEnvToken`.

The session reports through the `AgentSessionCallbacks` it is given, which it keeps until it is
closed. `AgentSession::prompt` runs one turn and blocks until the turn ends; along the way the
session sends `AgentEvent`s:

- `MessageChunk` and `ThoughtChunk` as the reply and the agent's reasoning stream in, each block
  ended by `MessageBoundary` or `ThoughtBoundary`;
- `ToolCallStarted` and `ToolCallUpdated`, with the files they touch and their diffs;
- `PlanUpdated`, `Usage`, `ModeChanged`, `ConfigOptionsUpdated`, `McpServerStatus` and `Warning`.

When the agent identifies a tool's MCP server, set `mcp_server` on the `ToolCall` or its
`ToolCallUpdate`. Use the server name from the session request. In a chat, Bruk counts
access as confirmed when the call reaches `Completed` or the agent explicitly reports
`McpServerState::Ready`. A permission decision alone leaves access unconfirmed.

**Send a boundary when a block is complete, and not otherwise.** Bruk redacts secrets from the
message and thought streams as they arrive, and has to hold back the end of each stream in case a
secret continues in the next chunk. It only flushes a stream at its boundary (and when the turn
ends). Tool calls, usage and the other events never flush, so they can be sent at any time.

Before the agent does something that needs permission, call
`AgentSessionCallbacks::request_permission` with a `PermissionRequest` (what kind of tool, the
command, the files and diffs, and the options the agent offers) and pass Bruk's
`PermissionDecision` back to the agent. Bruk decides from the session's `SandboxMode` and the
project's network policy, or asks the user (the call blocks meanwhile, so make it off the thread
that reads the agent's messages), and never chooses an "always" option. A module never answers a
permission request itself.

Bruk decides from the request's fields, never from `raw_input`, whose shape is each agent's own,
so fill in the ones that apply:

- `network_host` when the agent asks to reach a host. Claude's sandbox asks per host, as an
  `other` tool call with the host in its input.
- `escapes_sandbox` when approving runs the command outside the agent's sandbox altogether rather
  than inside it with more access. A Codex `workspace-write` escalation runs completely
  unsandboxed once approved. An agent running commands outside a command sandbox (Antigravity) marks every
  command, so the project's sandbox-escape policy decides each one. Bruk does the same for any
  agent whose module leaves `supports_command_sandbox` off, and warns at the start of a
  workspace-write session when that policy denies them.
- `tool_name` when the agent says which tool it's using, as Claude names it (`Bash`, `Edit`,
  `mcp__linear__create_issue`). Claude's adapter puts it in `toolCall._meta.claudeCode.toolName`.
  Leave it out of network requests.
- `mcp_server` when the agent says, in a way only it uses, which MCP server's tool it asks to call
  (Codex's `_meta.is_mcp_tool_approval`, Antigravity's `_meta.mcp.server`), and `tool_name` too
  when it says which tool, built with `mcp_tool_name(server, tool)` so the tool lists' rules
  apply. Bruk allows every request for its own server (see below), which it tells by
  `mcp_server` when the request has it, and otherwise by a `tool_name` of `mcp__bruk__<tool>`.
- `mcp_arguments` with the complete argument object of the pending MCP call, so Bruk can show
  the proposed change. Omit it if the provider doesn't supply the arguments.
- `mcp_server_unknown` (since API 0.3) when the request is to call an MCP tool but says neither
  which server's nor which tool, so you can't fill in `mcp_server` (a Codex approval whose tool
  call wasn't announced). Bruk refuses it in every mode, saying so in the transcript, since it
  can't check the call against the session's servers and tool lists. Don't mark it
  `escapes_sandbox`.

A request that names an MCP server or an MCP tool is an MCP call, whatever its `kind` (Codex asks
about one with an `execute` request): Bruk never treats it as a command, an edit or a sandbox
escape, so don't mark it `escapes_sandbox`. Every mode requires a started server and a call
the tool lists allow.

Declare `supports_mcp_tool_approval` only if your provider can hold every project MCP call for
a fresh host decision in a read-only chat, including on resume. Otherwise the host withholds
project servers from these chats. When `require_mcp_approval` is set, ensure repository rules
cannot skip the check. Each approval applies to precisely the pending call and its arguments.
Bruk refuses calls without an identifiable tool or trusted classification, allows classified
reads, and asks before each mutation unless the user approved that tool for the selected
agent. A mutation without `mcp_arguments` is refused even with that approval.
If you use Bruk's ACP client, `AcpAdapter::refine_mcp_approval` runs after
`refine_permission` in these chats. Use it to supply the pending arguments.

In other sessions the lists can decide a server-only request when they allow every tool
of the server.

```rust
// Claude's sandbox asking to reach a host.
let request = PermissionRequest::new(&call_id, &title, ToolKind::Other)
    .with_raw_input(raw_input.clone())
    .with_network_host(host);
```

Bruk refuses every `ToolKind::SwitchMode` request, in every mode, full access included
(`ToolKind::always_refused`): the step's or chat's mode decides what the agent may do, so the
agent can't switch itself into another one. Claude's "Approve Plan" is one, since it offers
`bypassPermissions`. Report them as `SwitchMode` all the same, so Bruk can tell.

## Sessions in a local module

The Rust SDK keeps the `AgentSession` returned by your provider and routes calls to it until
close. A workflow step opens a fresh session. A chat can ask to resume an earlier one. Respect
`replay_history` so someone reopening a chat doesn't see the same messages twice.

For a direct implementation, `agent.open_session` supplies a numeric `session` handle
and a start `request`. Reply with an object containing your agent's string `session_id`.
Keep the two separate. Bruk can pass the latter back in `resume_session_id` on another
connection. The handle is valid only for this open session on this connection.

- Use that handle for `session.prompt` (a turn `request`), `session.steer` (a `note`),
  `session.config_options`, `session.cancel` and `session.close`. Return the prompt outcome
  after sending all events for that turn, including usage if the turn failed.
- Send `session.on_event` with the handle and one `event`. Wait for the null reply before
  sending the next event on that session. Keep message and thought boundaries separate.
- Send `session.request_permission` with the handle and the structured `request`. Wait for
  a decision off the reader thread. Keep accepting Stop, steering and work for other
  sessions. Refuse a tool call if the answer arrives after cancellation or the connection
  closes.
- On close, stop the agent and release its processes and handles. Discard its environment
  token and any pending answers. Open a fresh session after reconnecting.

Bruk waits up to five minutes for a local module to open a session and up to 24 hours for
a prompt to finish. A configured quiet timeout or a user pressing Stop can end the turn
earlier. Acknowledge Stop promptly and finish sending usage before the turn returns.

## Tool lists

A Bruk agent's definition can restrict its tools (`tools.allow` and `tools.deny`), written with
Claude's tool names and rule syntax (`Bash`, `Bash(git log:*)`, `mcp__linear`). They reach the
module as `SessionStartRequest::tool_policy` (a `ToolPolicy`), whose rules (`ToolRule`) mean what
Claude's do: `Bash` covers `Monitor` and `PowerShell` (`COMMAND_TOOLS`), `Edit` covers `Write` and
`NotebookEdit` (`EDIT_TOOLS`), `Read` covers `LSP`, and an MCP server's name is spelled as Claude
does in tool names (`mcp__my.db__query` reads as `mcp__my_db__query`). Bruk refuses every
permission request they rule out, in every mode: by `tool_name` when the request has one, by `mcp_server` when it names only that, and by its
`ToolKind` otherwise (`ToolPolicy::check_kind`:
an edit is refused when a deny rule names `Edit`, `Write` or `NotebookEdit`, or when the allow
list names none of them). The step's context already
leaves out the MCP servers the lists rule out entirely. A server the agent's or step's `mcp:` list
names counts as allowed whatever the allow list says, so only a deny rule keeps it out: the lists
a module gets already allow its tools (`mcp__<server>__*`, from `ToolPolicy::allowing_mcp_servers`).

That only covers what the agent asks about first. So a module also:

- passes the lists to an agent that takes them, which covers the tools that don't ask
  (`factory_acp::tools::claude::denied_tools` goes into Claude's `permissions.deny`: the deny
  rules, and the built-in tools the allow list says nothing about);
- says, when a session starts, what its agent still can't be held to: what it does without asking,
  and rules Bruk can't check for it. The ACP client sends the adapter's `tool_policy_warning` as a
  `Warning` on `session/new`; `factory_acp::tools::gaps_by_kind` works it out for an agent that
  doesn't name its tools, from the kinds it asks about first in the session's mode and the MCP
  servers whose tools it uses without asking (`factory_acp::tools::mcp_servers_used_unasked`:
  Codex's and Antigravity's, in full access). Codex's warning comes from
  `factory_acp::tools::codex_gaps`, which names only the rules the lists write
  (`ToolGaps::named_by`), not the tools an allow list leaves out, most of which Codex has no tool
  for.

## Bruk's own MCP server

When Bruk gives a session tools of its own (subagents' start and wait tools, say), the request
carries `bruk_mcp_server`: an MCP server always named `bruk` (`BRUK_MCP_SERVER`), served by a
small relay the agent starts over stdio. Its socket is in its arguments and the session's token in
its environment (`BRUK_MCP_TOKEN`), which is a secret: Bruk redacts it, so don't log the entry
yourself, and never put it on a command line or in a file. The socket serves one connection with
the token at a time, so have the agent start the relay once per session; one started again after
the first has ended connects as usual. It isn't in `mcp_servers`, and a server of the project's
with that name, or one whose tools Claude would name `mcp__bruk__…` too (`bruk__db`, `bruk_`;
`mcp_server_name_reads_as`), is left out of the session, with a warning. The relay is Bruk's own
app, started in helper mode (`Bruk --bruk-mcp-relay <socket>`), so it opens no window. A session
whose agent can't start stdio servers (`supports_mcp_stdio`), or that Bruk has no relay for, gets
no `bruk_mcp_server` and opens without Bruk's tools, with a warning that subagents aren't
available.

Give it to the agent on every open (`session/new`, `session/load` and `session/resume`) the way the
agent takes it, and keep the agent from asking about its calls where it can be told, since nobody
should be asked about them:

| | Claude | Codex | Antigravity |
|---|---|---|---|
| Where it goes | ACP `mcpServers` | `mcp_servers.bruk` in `CODEX_CONFIG` (`factory_acp::bruk_mcp::codex_mcp_servers`, part of `factory_acp::sandbox::codex::session_config`), with its calls approved, run side by side and allowed 600 s | ACP `mcpServers`, with `bruk` in `_meta.antigravity.eagerMcpServers` (`factory_acp::bruk_mcp::antigravity_meta`, part of `factory_acp::sandbox::antigravity::session_meta`) |
| Not asking | `permissions.allow: ["mcp__bruk"]` in its settings, without the tool lists' deny rules that could be about it, which would win (`ClaudeSandbox::session_meta` does both). The repository's own deny rules can't be left out, so the module's `open_session` takes the server out of a session whose repository denies its tools, with a warning (`sandbox::claude::leave_out_denied_bruk_tools`) | `default_tools_approval_mode = "approve"` in the entry | Can't be told: Bruk allows each request |
| How a request names it | `tool_name` from `toolCall._meta.claudeCode.toolName` | `mcp_server` and `tool_name`, from `sandbox::codex::refine_permission` | `mcp_server` and `tool_name`, from `sandbox::antigravity::refine_permission` |

The ACP client puts the server in `mcpServers` with the others unless the adapter's
`bruk_mcp_server_over_acp` says not to (Codex's does). It does the same with each of the session's
other servers unless `mcp_server_over_acp` says not to: Codex's keeps back the ones the
repository's `.codex/config.toml` also defines, which go in `CODEX_CONFIG` (see
[The repository's own settings and instructions](#the-repositorys-own-settings-and-instructions)). Bruk allows every permission request for the
server, in every mode, whatever the tool lists and the step's `mcp:` list say, so a request that
names it never reaches a person. Its tools ask
Claude to run them side by side (`readOnlyHint`) and to load them up front
(`anthropic/alwaysLoad`), and its `instructions` describe them. Antigravity ends every MCP call at
3 minutes whatever it's told, so Bruk's tools answer well within that.

## The agents' own subagents

Bruk runs subagents itself, as child sessions on their step's or chat's agent, so an agent's own
subagents must be off in every session, so that work is handed only to the subagents its Bruk
agent declares and they're held to their definitions. Turn them off on every open, parents and
children alike:

| | Claude | Codex | Antigravity |
|---|---|---|---|
| Turned off by | `permissions.deny` for `Agent`, `Task` (its name up to Claude Code 2.1.62, claude-agent-acp 0.19.x, which can still be pinned), `Workflow`, `ListAgents` and `SendMessage` (`ClaudeSandbox::session_options` adds `sandbox::claude::OWN_SUBAGENT_TOOLS`) | `agents.enabled = false` and `features.multi_agent_v2 = false` in `CODEX_CONFIG` (`sandbox::codex::session_config`): `agents.enabled` only applies while `multi_agent_v2` is off, so don't leave that to Codex's default; `features.multi_agent = false` isn't enough | `_meta.antigravity.disabledTools: ["invoke_subagent", "run_workflow"]` on `session/new`, `session/load` and `session/resume` (`sandbox::antigravity::session_meta`) |

A child session never gets Bruk's own tools, so there's one level of subagents only.

The host calls `check_prompt` just before each prompt. Fail there for what the session finds in the
way before the agent gets anything, such as a login that changed since it opened, and a reply waiting
to be sent is kept. An error from `prompt` itself, other than `ModelUnavailable`, can mean that the
agent has the prompt, so Bruk never sends that reply again. Don't repeat the check in `prompt`.

`cancel` and `steer` are called from another thread while `prompt` runs; `cancel` asks the agent to
stop the turn, and `prompt` then returns `StopReason::Cancelled`. `close` ends the session and
everything it started. Besides Stop, the host cancels a turn that sends no event other than a
`Usage` report, and no permission request, for the project's step timeout (time a request waits for
a person doesn't count, nor, for up to twice the timeout, time a tool call runs, from its
`ToolCallStarted` to the `ToolCallUpdated` that says it completed or failed; what its subagents send
counts as its own, what the agent sends about its calls of Bruk's own tools doesn't, and while its
subagents run, only its other tool calls and permission requests count), and stops the session's
processes if the turn hasn't ended 5 s later, so pass on what the agent reports as it works, a tool
call's end included, rather than holding it back.

Errors are `AgentError`s, and Bruk acts on the variant: `NotInstalled` offers the fix,
`AuthRequired` holds the step's run at the step, or locks the chat as needing sign-in, until the
agent is signed in (see [Signing in](signing-in.md#sign-in-errors)), or before the step when its
session can't be reopened for it, `QuotaExceeded` says when to
try again, `ModelUnavailable` holds the run before the step when the session can't be put on the full
version ID it was asked for, or has left it by the next prompt (`pins_model_version`; find its
entry with `offered_model`, and send nothing on another model; an error that isn't about the
model, such as a timeout, stays what it is), `QuotaExceeded`, `Timeout` and `ProcessFailed` hold it too when the step was going back to a
session it had, so give them only when the session may still be there, and `McpServerFailed` with
`blocks_session` offers to start again without that server. A session that didn't open in time is a plain `Timeout`, whatever its MCP servers were doing, and Bruk
offers to try again, never to start without a server: open the session without waiting for the
servers to start, as every agent Bruk runs does, and report a server once the agent says it
failed. An MCP server that fails without stopping the session is an `McpServerStatus` event with
`McpServerState::Failed` instead; report `McpServerState::Ready` once a server starts, which clears
the last error Bruk shows for it straight away.

## Sessions over ACP

`factory_acp::client` implements all of this for an agent that speaks ACP v1, on the official SDK
(`agent-client-protocol`). The agent module describes what its agent does differently in an
`AcpAdapter`, whose hooks all default to the protocol's own behaviour, and forwards
`open_session`:

```rust
use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions, merge_json},
    instructions::{self, RepoInstructions},
    sandbox::{self, claude::ClaudeSandbox},
};

struct Claude {
    sandbox: ClaudeSandbox,
}

impl AcpAdapter for Claude {
    fn label(&self) -> &str {
        "Claude"
    }

    // On every session/new, session/load and session/resume: the repo's own settings, hooks and
    // CLAUDE.md when the session includes them, never the user's or the repo's MCP servers, and
    // no auto memory. Bruk's own settings (ClaudeSandbox::session_meta) win over the repo's, and
    // turn its hooks off in a read-only session.
    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        let sources: &[&str] = if open.request.include_repo_instructions {
            sandbox::claude::PROJECT_SETTING_SOURCES
        } else {
            &[]
        };
        let mut meta = json!({
            "claudeCode": { "options": {
                "settingSources": sources,
                "strictMcpConfig": true,
                "settings": { "autoMemoryEnabled": false },
            } }
        });
        merge_json(&mut meta, Value::Object(self.sandbox.session_meta(open.request)));
        meta.as_object().cloned().unwrap_or_default()
    }

    // Set after every open (the session fails if the agent refuses it), and again before any turn
    // that finds the agent in another mode.
    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(self.sandbox.mode_for(request).to_owned())
    }

    // network_host for the sandbox's per-host requests, escapes_sandbox for unsandboxed commands.
    fn refine_permission(&self, _raw: &Value, request: PermissionRequest) -> PermissionRequest {
        self.sandbox.refine_permission(request)
    }

    // Claude loads CLAUDE.md with the repo's settings, so Bruk adds nothing.
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::loaded_when_included(instructions::CLAUDE_FILES)
    }

    // What of the repo's settings Bruk can't hold the session to: hooks that can approve tool
    // calls or run commands, unless it's read-only, and skills and commands that allow tools
    // while they run.
    fn repository_settings_warnings(&self, request: &SessionStartRequest) -> Vec<String> {
        sandbox::claude::repository_settings_warning(request).into_iter().collect()
    }
}

fn open_session(
    &self,
    ctx: &ModuleContext,
    request: SessionStartRequest,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    cancel: &CancelToken,
) -> Result<Arc<dyn AgentSession>, AgentError> {
    let options = ClientOptions::for_host(ctx.host())
        .with_terminal_auth(true)
        .with_session_notices(true);
    let adapter = Arc::new(Claude { sandbox: ClaudeSandbox::new(true) });
    let connection = AcpConnection::spawn(ctx, self.agent_spec(ctx, &request)?, options, adapter, cancel)?;
    Ok(connection.open_session(&request, callbacks, SessionOptions::new(), cancel)?)
}
```

What the client does:

- **The process** is started through `ProcessService::spawn_piped`, so process groups, deadlines
  and Stop apply, and its stdin and stdout are handed to the SDK. Each connection runs on a worker
  thread of its own; every call blocks the calling thread instead. `clientInfo.name` is always
  `bruk`. Lines the agent prints on stderr are logged (`stray_line_level` drops or demotes them)
  and the last few go into the error when it exits.
- **Opening** uses `session/new`; reopening uses `session/resume` when no history is wanted and the
  agent offers it, and `session/load` otherwise, dropping what it replays unless
  `replay_history` is set. Every open passes the MCP servers the agent can reach (but those the
  adapter's `mcp_server_over_acp` keeps back), the extra folders,
  Bruk's instructions and the repository's when the adapter has Bruk read them (ACP's
  `systemPrompt` append by default; Antigravity overrides `apply_system_prompt`) and the adapter's
  `_meta`, then sets the mode, the model, the effort and
  the other options with `session/set_config_option` (`config_settings`), because Codex puts them
  back to the defaults on every reopen. A setting for the mode option never replaces the adapter's
  mode, and a turn that finds the agent in another mode (one it switched itself into, with a
  warning) puts it back first, so the step's mode always wins.
- **Events** follow the redaction rules above: a boundary when the other stream starts, when a new
  message starts, when a tool call starts, and when the turn ends. A notice naming one of the
  session's MCP servers becomes its `McpServerStatus`; anything an agent reports its own way goes
  through an `EventFilter` from `event_filter` (Codex's failed `mcp__<name>__startup` tool call).
  Its `end_turn` runs as the turn ends, however it ends, before the turn's boundary and usage, to
  report what `filter` held back until it knew what came after (Antigravity's last message, which
  may be the server's error, and Codex's last message chunk without a `messageId`, which may be
  Codex's error). Codex's module reads its errors that way because codex-acp 2.13.0 reports a
  failure as one only to a client that declares JetBrains' typed session failures
  (`_meta.jetbrains.air.sessionFailure`), and any `_meta.jetbrains.air` makes it treat the client
  as JetBrains Air throughout: its approval requests change (in a read-only session, a command
  that looks read-only could leave the sandbox without asking), so does how it reports tool output,
  and each turn makes another model call.
- **Permission requests** are filled in from the tool call they're about (`refine_permission`
  adds what only the agent's input says), and run off the connection's thread while the host
  decides. Claude's `allow-with-updates` and Codex's
  `allow_for_session` and `accept_execpolicy_amendment` are reported as `AllowAlways`, so Bruk never
  picks them. Stop answers the ones still waiting as cancelled.
- **Usage**: each turn's `UsageReport` has the prompt answer's tokens, each counted once (input
  without the cached ones, output without the reasoning ones, read off the total when the adapter's
  `input_tokens` doesn't say), the context window from `usage_update`, the model, and the change
  in the running cost, which carries on across reopens; `cost_is_estimate` marks the agent's own
  figures at list prices.
  A turn that fails, times out or isn't answered after Stop still reports what the session saw
  (the answer's tokens when it answered, the context window and the change in the running cost).
  Nothing waits for a cost after the answer: what the running cost goes up by between turns (the
  agent's own work after a turn, such as Claude's when a background command finishes) is sent as
  it comes, as a `UsageScope::AfterTurn` report of its own, and the next turn doesn't count it
  again. An agent that reports no cost (Codex, Antigravity) gets none, and the host counts its
  tokens with no cost. Pass the total the module kept (`AcpSession::cost_total_micros`, read once the session
  is closed so it has what came after the last answer) as `SessionOptions::cost_baseline_micros`
  when reopening a session whose agent doesn't report it while reopening.
- **Steering** sends `_session/steering` with the adapter's `steering_meta`; **cancel** sends
  `session/cancel`; **close** sends `session/close` and, by default, stops the agent.
- **Errors** become structured `AgentError`s: `-32000` is `AuthRequired` unless it names one of the
  session's MCP servers or passes on the MCP SDK's own error (sign-in wording alone isn't, since an
  MCP server's error can carry it too; see [Signing in](signing-in.md#sign-in-errors)), quota
  wording is `QuotaExceeded`, an error naming one of the session's MCP servers while opening is
  `McpServerFailed` with `blocks_session`, an open the agent doesn't answer within
  `ClientOptions::request_timeout` (60 s) is a plain `Timeout`, whatever its MCP servers are doing,
  and an agent that exits is `ProcessFailed` with its exit code. What the agent reported before a
  `session/new` it never answered still reaches the session's callbacks, a server's failure
  included. A notice that an MCP server failed becomes its `McpServerStatus`, from the notice's
  title and description, since Claude's carry no `_meta`: `MCP server "x" failed to start`, or
  `2 MCP servers failed to start` with the servers named in the description, which fails each of
  them.
  `classify_error` runs first for anything an agent words its own way.

## Sandbox modes

Bruk's permission policy is the same for every agent, but agents differ in what they ask about
before acting. `factory_acp::sandbox` maps each `SandboxMode` onto the agent's own modes so the
policy sees what it has to decide, and the agent's own sandbox stops the rest:

| Bruk mode | Claude (`sandbox::claude`) | Codex (`sandbox::codex`) | Antigravity (`sandbox::antigravity`) |
|---|---|---|---|
| Read-only | `default`, with `Edit`, `Write` and `NotebookEdit` denied and the command sandbox keeping the workspace read-only | `read-only` | `default`; Bruk reverts whatever changes anyway |
| Workspace write | `acceptEdits` with the command sandbox on, `default` without it or when the tool lists keep it from any command | `permission-profile:bruk-workspace` when [session sockets](../../agents/openai-codex.md#sandbox) are supported, otherwise `workspace-write` | `default`, so every edit asks and Bruk keeps them inside the working directory, and every command is a sandbox escape |
| Full access | `default` with the command sandbox off; Bruk allows each request once | `agent-full-access` | `default` with `--dangerously-skip-permissions` at launch |

- **Claude.** Write `sandbox::claude::config_settings()` to `<CLAUDE_CONFIG_DIR>/settings.json`:
  only that file turns off `auto` (a classifier approves actions) and `bypassPermissions`, and
  makes sessions start in `default`. `ClaudeSandbox::session_meta` adds the session's command
  sandbox, the tools its mode and tool lists deny, and `allowDangerouslySkipPermissions: false` to
  `_meta.claudeCode.options`. It denies `ScheduleWakeup` in every session, even if the agent's
  tool list allows it. When the tool lists allow only some commands, sandboxed commands ask
  first too, so Bruk can check each one. `ClaudeSandbox::session_mode` takes the session's tool
  lists, and picks `default` over `acceptEdits` when they keep Claude from any command
  (`factory_acp::tools::claude::commands_restricted`): `acceptEdits` runs `mkdir`, `rm` and the
  like in the working directory without asking, whatever an allow rule like `Bash(git:*)` says.
  Pass `ClaudeSandbox::new(false)` when the command sandbox doesn't work on the machine: commands
  then count as escaping it, and Bruk refuses them outside full access. `plan` is never used.
- **Codex.** Start the adapter with `sandbox::codex::INITIAL_MODE_ENV` (`INITIAL_AGENT_MODE=read-only`)
  so no session ever starts in `agent`, where a reviewer model approves writes outside the
  workspace. `codex::refine_permission` marks every `execute` request `escapes_sandbox`: Codex
  only asks to run a command outside its sandbox, with none at all once approved. An MCP tool
  approval is an MCP call instead, never an escape: it names its server and, from the `tool_call`
  announced before it with the same id, its tool. The approval Codex sends when several calls to a
  server are waiting names only the server. Declare `refusal_cancels_turn`, since refusing ends
  the whole turn, and `protected_folders` (`.codex`, `.agents`, `.git`), so Bruk asks or refuses
  rather than approving the edits Codex's sandbox protects.
  For session sockets, register the profile name in the private home so the adapter lists it.
  Keep the socket path in the session's `CODEX_CONFIG` only. The profile extends `:workspace`
  and requires Codex's network proxy with no allowed domains. Verify proxy enforcement before
  enabling the profile on another version. Without the proxy, enabling the profile's network
  would give commands direct network access.
- **Antigravity.** Keep `enforces_read_only` off and let Bruk run read-only sessions in a
  throwaway copy or check a dedicated worktree. The CLI process and its children inherit the
  session’s macOS file-access restrictions. `antigravity::refine_permission`
  names the MCP server and tool of a tool call and marks every `execute` request
  `escapes_sandbox`, so the project's sandbox-escape policy decides each command: denied unless
  the project asks.

## The repository's own settings and instructions

When `include_repo_instructions` is on, the host adds a list of tracked
`.agents/skills/<name>/SKILL.md` files from `working_dir` to `SessionStartRequest::system_instructions`.
Pass the instructions through on every open, including when the chat has no named agent.
Keep personal and bundled skill discovery off. The agent reads a matching skill with its
ordinary tools under the session's existing permission policy. A session that opts out
still gets the full text of explicitly declared Bruk skills.

Every session treats its project as trusted: when it includes the repository's own settings, hooks
and instructions (`SessionStartRequest::include_repo_instructions`, on by default), the agent loads
them itself, `CLAUDE.md` and `AGENTS.md` included, and when it doesn't, the module keeps all of
them out where it can. Bruk's own rules still win where the repository's settings would loosen a
session, and what a module can't hold its agent to, a new session says in a warning
(`AcpAdapter::repository_settings_warnings`):

| Agent | Trusted | Left out | Bruk's rules over the repository's |
|---|---|---|---|
| Claude | `settingSources: ["project", "local"]` (`sandbox::claude::PROJECT_SETTING_SOURCES`) | `settingSources: []` | `ClaudeSandbox::session_options` turns the repository's allow rules into ask rules (`ProjectSettings::ask_rules`), and `ClaudeSandbox::mode_for` keeps a session whose repository adds working folders out of `acceptEdits`; `--settings` wins over the repository's sandbox settings, and `strictMcpConfig` keeps its `.mcp.json` out. Its deny rules win over everything in `--settings`, so a session whose repository denies Bruk's own tools (`ProjectSettings::bruk_denials`) goes without Bruk's own server, and says so (`sandbox::claude::leave_out_denied_bruk_tools`). A read-only session gets `disableAllHooks: true` in `--settings`, which turns off the hooks of every settings file but leaves `claude-agent-acp`'s own SDK hooks running. Hooks that can approve tool calls or run commands (`ProjectHooks`), in a session that isn't read-only, and skills and commands with `allowed-tools`, are warned about (`sandbox::claude::repository_settings_warning`) |
| Codex | each folder `trusted` in the private `config.toml`, `features.hooks = true` in `CODEX_CONFIG` | `untrusted`, `features.hooks = false`, `project_doc_max_bytes = 0` | `sandbox::codex::session_config` pins `approvals_reviewer = "user"`, `sandbox_workspace_write` (network off, no extra writable roots) and both `features.apps` and `features.plugins` off. The mode set after every open replaces the repository's `sandbox_mode` and `approval_policy`. Bruk checks the repository's MCP entries before launch, as described below. Every session warns about repository rules when present. The adapter trusts the session's folders itself, so those rules can apply even in read-only sessions or when repository instructions are left out. |
| Antigravity | writable sessions can read repository hooks | process file-access rules hide repository customizations and instruction files | read-only sessions also deny reads of hook definitions in working and additional directories |

**Codex MCP entries.** A session with Bruk's own server refuses any `[mcp_servers.bruk]` in the
repository's `.codex/config.toml` before starting the adapter. The user must remove or rename the
entry. A session without Bruk's server disables the repository's entry with `enabled = false`,
as it does for other repository servers outside the session.

When the repository also names one of the session's project servers, the module moves the server
into `CODEX_CONFIG`. An ACP `mcpServers` entry would replace the session settings for that name.
In `CODEX_CONFIG`, `sandbox::codex::asking_mcp_server` sets `enabled = true`, sets
`default_tools_approval_mode = "prompt"` and sets `approval_mode = "prompt"` for every tool the
repository lists. Other repository keys still merge. With `require_mcp_approval`, the
module rejects `env`, `cwd` and `http_headers` from the repository's Codex entry so they
cannot change the trusted definition.
Before launch the module rejects conflicting transports and repository keys that read the
adapter's environment (`env_http_headers`, `bearer_token_env_var`, `env_vars`). A blocking
`AgentError::McpServerFailed` names the project server so the host can offer **Start Without It**.

Moving a server puts its `env` and `http_headers` values, including literals from the MCP file,
in the `codex-acp` environment. Same-user processes can read them with `ps -E`.
`codex-acp` 2.13.0 omits startup failure reports for those servers, so the session warns about
that limitation.

Hooks run outside the agent's sandbox and the host's permission questions, so a read-only session
runs none of them, a subagent's following its own mode: Claude's module turns them off in its
settings, and Antigravity’s CLI process cannot read hook definitions. Codex doesn't
run the repository's hooks.

None of the built-in agents needs Bruk to add the repository's instruction file to the system
prompt. An agent that can't load it itself can have the client read it: when a session includes
them, the client reads the file and adds it to the system prompt after Bruk's own instructions,
each in its own tagged block (`<bruk_instructions>`, then
`<repository_instructions file="CLAUDE.md">`). The adapter's `repo_instructions` says how its
agent gets them, from `factory_acp::instructions`:

| Agent | `repo_instructions` |
|---|---|
| Claude | `RepoInstructions::loaded_when_included(CLAUDE_FILES)`: Claude Code loads them with the repository's settings |
| Codex | `RepoInstructions::loaded_when_included(CODEX_FILES)`: Codex loads them in a trusted folder |
| Antigravity | `RepoInstructions::loaded_when_included(ANTIGRAVITY_FILES)`: process file-access rules control whether the CLI can read `GEMINI.md` and `AGENTS.md` |
| Another agent | `RepoInstructions::read(files)`: the client reads the first of `files` that the working directory has |

What `RepoInstructions::read` reads:

- Only the first of the files that the working directory has is read, and only from the working
  directory: not its parent folders, the home folder or the agent's config folder. Settings files
  and hooks are never read.
- A link is followed only to a file inside the working directory (`CLAUDE.md` linking to
  `AGENTS.md` is fine). One that leads out of it is left out with a warning, so nothing from
  outside the workspace reaches the model. Only regular files are read.
- At most 32 KiB (`DEFAULT_MAX_BYTES`, Codex's own `project_doc_max_bytes`; `with_max_bytes`
  changes it). A longer file is cut on a character boundary, with a warning in the transcript and
  a note in the prompt saying where the rest is.
- The file is read again on every `session/new`, `session/load` and `session/resume`.
- A session that leaves them out gets Bruk's instructions alone.
