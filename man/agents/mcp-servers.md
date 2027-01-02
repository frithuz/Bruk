# MCP servers

Workflow steps and chats get MCP servers from one place: the repository's MCP file,
`.agents/mcp_config.json`, or `.mcp.json` when that file doesn't exist (never both). The
format is the usual `mcpServers` object. Remote servers can give their address as `url`,
`serverUrl` or `httpUrl`, and use SSE with `"type": "sse"`. Bruk skips entries marked
`"disabled": true` and entries it can't use. Use letters, digits, `-` and `_` in server names
and supply either a `command` or a URL. Put secrets in as `${VAR}`.
[Read-only chats](#read-only-chats) also require you to trust the server in Project Settings.

```json
{
  "mcpServers": {
    "playwright": { "command": "npx", "args": ["-y", "@playwright/mcp"] },
    "linear": {
      "serverUrl": "https://mcp.linear.app/mcp",
      "headers": { "Authorization": "Bearer ${LINEAR_TOKEN}" }
    }
  }
}
```

Bruk reads the file from the working directory of each step and chat turn as it starts: the
run's or chat's worktree, or the project's checkout. A branch's MCP changes apply on that
branch. Edits in your checkout reach a worktree run only once they're committed, and an
agent's edit to the file in its worktree applies from the next step or turn.

**`bruk` is reserved.** It's the name of Bruk's own MCP server, which serves the start and wait
tools of [subagents](subagents.md). So are names whose tools agents would take for its tools:
names that start with `bruk__` (`bruk__db`), and `bruk_`. A server with one of these names in
the file is left out of every step and chat, even one that names it, and the step's transcript or
the chat says to rename it. In the repository's `.codex/config.toml`, any `[mcp_servers.bruk]`
entry stops a step or chat with subagents before Codex starts. Remove or rename the entry to
continue. **Start Without It** applies only to project servers. In a session without subagents,
Bruk turns the repository's `bruk` server off. The agent starts Bruk's own server as a stdio
relay to the Bruk you're using. The relay opens no window and ends with the step's or chat's
session (`ps` shows it as `Bruk --bruk-mcp-relay`).

**Secrets.** Bruk fills `${VAR}` (or `${VAR:-default}`) from the agent's environment and
nothing else: the project's variables and its "Agent and steps" secrets (Project Settings ›
Environment, and app secrets shared with the project), whatever the case of the name. A variable
only Bruk's own environment has, such as `HOME`, counts as not set. The agent can read those
values too; Bruk keeps no secrets that only MCP servers get. A server that needs credentials the
agent shouldn't see should use the agent's own sign-in for it instead.

Bruk fills in each `${VAR}` itself, in a server's command, arguments, `env`, URL and headers,
and hands the servers to the agent as each session opens, writing them to no file. So all three
agents get the same servers whichever file they came from; none of them reads the MCP file
itself. The agent starts each stdio server with its command, arguments and `env`. A value in
`command` or `args` is part of the server's command line, which other processes on the Mac can
read (`ps` shows it), so give a stdio server its secrets through `env`.

If the repository's `.codex/config.toml` also names a project server, Bruk gives Codex that
server in `CODEX_CONFIG`. Its `env` and `http_headers` values, including secrets written
literally in the MCP file, are then in the `codex-acp` process environment. Other processes
running as your user can read them with `ps -E`. Bruk still accepts extra `env` keys in the
Codex entry except in read-only chats, where it refuses extra `env`, `cwd` or `http_headers`
settings from that file. It refuses `env_http_headers`, `bearer_token_env_var` and `env_vars` there because
they read from the adapter's environment. Remove the named keys or choose **Start Without It**
for that server. See [Codex sessions](openai-codex.md#sessions).

Project Settings › Environment lists each variable the servers need under **Needed by MCP
Servers**, with the servers that use it and where its value comes from, or **Missing** with
**Add**. Secrets saved as "MCP servers only" before that option was removed stay stored but reach
nothing: Bruk lists them once in the Inbox, and each one's secret screen, or **Switch to Agent and
Steps** in that list, can switch it to "Agent and steps".

**Narrowing.** An agent or step can name the servers it needs (`mcp: [linear]`); it then gets
only those, the agent's and the step's lists together, and each of them has to work. The step
inspector's **Technical details › Agent › Config** row lists the servers chosen for a step (`MCP: linear`, or `MCP: none`).

**Tool lists.** An agent's tool allow list (`tools.allow`) leaves out the servers it doesn't
mention (`mcp__linear`), unless something names them. The built-in agents' allow lists mention no
servers, so a step with one of them and no `mcp:` list gets no servers. A server the agent's or
step's `mcp:` list names counts as allowed by the tool list. So a step with `agent: implementer`
and `mcp: [linear]` gets Linear. Read-only chats also check the server and each tool as described
below. Two tool rules still apply to a named server: a deny rule about the whole server (`mcp__linear`, `mcp__linear__*` or
`mcp__*` under `tools.deny`) keeps it out, and the step's transcript or the chat says so, naming
the server and the rule; and an allow list that mentions some of its tools
(`mcp__linear__get_issue`) allows only those. When an allow list leaves a server out, the step's
transcript or the chat says which servers the session started without. A rule names a server as
the MCP file does; Bruk reads anything in the name but letters, digits, `-` and `_` as `_`, as
Claude does in its tool names, so `mcp__my.db__query` is the rule `mcp__my_db__query`. Rules
about Bruk's own server don't apply to its tools (see [Subagents](subagents.md)).

## Read-only chats

To look up issues while keeping your workspace read-only, open **Project Settings › MCP servers**
and choose **Review tools** under the tracker. You can review existing selections without
connecting. To get the current list, check the server definition first.

- For a remote server, **Connect and list tools** sends the configured headers to its URL.
- For a local server, **Start and list tools** runs the command in your project folder.
  Startup itself can change files or contact services. Only start a program and arguments
  you have checked, including any scripts they load. Use an absolute command path and fixed
  arguments. Put variables in headers or the command's `env`.

Bruk asks for the tool list without calling any tools. New tools start unchecked. A server's
`readOnlyHint` suggests the **Read without asking** group. Tools without a positive hint go
under **Ask before changes by default**. Check what each tool does before selecting it.

- Select reads such as `get_issue` under **Read without asking** to let them run immediately.
- Select tools such as `create_issue` or `update_issue` under **Ask before changes by default**
  to review each call unless you [make an exception for an agent](#allow-changes-for-one-agent).
- **Move to reads** and **Move to changes** let you correct the grouping. Moving a tool
  clears its checkbox. **Select all** and **Deselect all** affect just their group.

Choose **Trust server and save** or **Trust command and save**. Unchecked tools stay blocked.
Trusting a local command lets it start automatically in eligible read-only chats. When editing
an existing selection, choose **Save changes**. Saving with no tools selected removes trust.

Bruk saves your choices locally for this project. A changed URL, command, arguments, headers or
environment definition needs a fresh review. Changing the value of a referenced secret keeps the
same definition. **Stop trusting** removes access from the next turn. A trusted server can start
even without a selected agent or an `mcp:` list. Server selections, tool restrictions and servers
you left out still apply. A provider that can't wait for approval before every call gets no project
servers.

When a change needs approval, the chat shows the server, tool and proposed arguments,
including the target, with sensitive values hidden. **Allow Once** covers only that pending call. Even an identical repeat asks
again. **Deny**, Stop, a timeout or an unavailable prompt leaves the change unmade. The chat
and its subagents keep read-only access. Bruk refuses a call it can't identify, including when
Codex asks about several pending calls by server alone. It also refuses a change without
arguments to review.

### Allow changes for one agent

You can let Planning create and update issues without a prompt while keeping the workspace
read-only. In the repository, give [the agent](../projects/definitions.md#agents) an exact
allow rule for each tool it needs. For example, save this as `.agents/bruk/agents/planning.md`
for an MCP server named `issues`.

```markdown
---
name: Planning
sandbox: read_only
tools:
  allow: [Read, Grep, Glob, mcp__issues__get_issue, mcp__issues__create_issue, mcp__issues__update_issue]
---
Plan the work and keep the issue tracker up to date.
```

1. Open **Project Settings › MCP servers › Review tools** for `issues`. Select `get_issue`
   as a read and `create_issue` and `update_issue` as changes.
2. Under **Allow changes without asking**, check the tools under **Planning · project/planning**
   and save. You can check just one and review every call to the other.
3. Select **Planning** in a **Read-only** chat. Planning can now use the checked tools
   on any issue the server account can reach. This applies to every call in this project's
   read-only chats with Planning. The workspace stays read-only.

Only tools named individually in `tools.allow` appear here. A server name or wildcard alone
doesn't qualify. Deny rules still apply. **Select all** in the changes group never
grants exceptions. Each person reviews exceptions locally. A repository edit alone
can't grant them.

Other agents, chats without an agent and subagents still ask before changes. If the resolved
agent definition, an attached skill or an [included file](../projects/definitions.md#included-files)
changes, review the exceptions again. To restore prompts from the next turn, uncheck the exception
and save. Unchecking the tool in the
changes group blocks it for everyone in the project's read-only chats.

## Workflow steps and other chat modes

In read-only workflow steps and workspace-write steps and chats, all three agents ask Bruk
before calling an MCP tool. Bruk allows the call when the session started its server and the
agent's tool lists allow that tool. A tool list without `Bash`, like the built-in planner's or
reviewer's, still permits eligible MCP calls. Bruk checks these calls separately from commands,
so the project's network and sandbox-escape settings don't apply. When several of Codex's calls to
one server are waiting, it asks about them without saying which tool each is: Bruk then allows the
call when the tool lists allow every tool of that server, and refuses it, saying why, when they
allow or deny only some of them. A Codex call that doesn't say which server it's for is refused,
and the step's transcript or the chat says so: Bruk can't check it against the session's servers
and the tool lists. The repository's own `.codex/config.toml` can't approve calls to a server
Bruk gives Codex either (see [Codex](openai-codex.md#sessions)). In full access Codex and
Antigravity call MCP tools without asking, so rules about individual tools can't hold them
there. The session warns you when it starts. A server the lists rule out entirely stays off.

**Read-only workflow steps** still get only the servers their agent or step names, and none
without an `mcp:` list. The session says which servers it started without. A step can name
a server in its input.

```yaml
id: triage
initial: inspect
states:
  inspect:
    invoke:
      id: triage_issue
      src: bruk.agent
      input:
        agent: reviewer
        prompt: Triage the issue.
        mcp: [linear]
      onDone: {target: done}
  done: {type: final}
```

To check which servers the chat agent has reached, open **Context** in the chat and scroll
to [MCP servers](../chats/README.md#mcp-servers). That list reflects the servers offered to
the main agent for the turn, which can differ from the list in Project Settings.

## When a server doesn't work

Bruk says so before the agent starts if it can tell (an invalid
file or entry, a `${VAR}` that isn't set, a server a step names that the file doesn't have or
turns off), and afterwards from what the agent reports. Either way the step or chat shows a
banner, red when the server stopped the work and amber when the agent went on without it, the
Inbox gets a **Setup** item with **Set Variable…** or **Open MCP Servers…** and **Dismiss**, and
macOS shows a notification. A server an agent or step names stops the work when it fails.
Otherwise the agent carries on without it.

An earlier error can clear when a later turn ends without a report of another failure.
If the agent said nothing about the server and didn't use a tool on it, **Context** still
shows **Unconfirmed**.

**When the agent reports it.** No agent waits for its servers before it opens a session: each
starts them alongside, and says which failed in its own way once the session is open. Claude says
so as the first turn starts (one server by name, or several at once), Codex as soon as the session
is open (but not for a server the repository's `.codex/config.toml` also defines, which the
session warns about: see [Codex](openai-codex.md#sessions)), and Antigravity, which starts its servers at the first turn, in its reply to it. So a
server that fails shows as the step's or message's turn starts, not while the session opens, and
a server that never finishes starting doesn't hold the session up: Claude gives up on it after its
MCP start timeout (**Start timeout (ms)** under MCP servers on its settings page, 5 seconds unless
changed) and Codex after 30 seconds, and then report it like any other failure.

**Start without it.** A server an agent couldn't start that stops the work (one an agent or
step names, or one that keeps its whole session from starting, as with Antigravity) can be left
out instead. A workflow step waits, paused, with **Start Without It** for one server, or a
**Start Without '…'** button for each and **Start Without All of Them** when there are several,
and **Stop Run**. It applies to that step and its subagents only; the run's later steps get the
server again. A chat's red banner for each server has **Start Without It**, which leaves that
server out of the chat and its subagents from then on (a new chat gets it again) and sends the
message again, and **Start Without All of Them** when other servers stopped the same message; when
the agent went on without a server, **Leave It Out** keeps the chat's later turns from waiting for
it. Over its composer, the chat lists the servers it starts without, each with **Add Back**, which
starts that server again from the chat's next message. Codex can't reach SSE servers:
such a server is reported the same way before Codex starts, and only that server is left out.

**A session that doesn't open in time** (a minute) blames no server, whatever its servers are
doing, since no agent waits for them: the step waits with **Try Again** and **Stop Run** ("Claude
didn't open the session within 60 s. Try again, or stop the run."), and the chat's error has
**Try Again**, which sends the message again. Neither leaves a server out.

**Project Settings › MCP servers** shows the file as the project's checkout has it. Choose
**Open** to edit the file in its default app. The page shows each server's kind (stdio, http or
sse), its command and arguments or URL, its env variables or headers by name (with values only
where they use `${VAR}`, since others may be tokens), the variables it needs (and which of them
are app secrets shared with the project), and whether it's disabled. An entry Bruk can't use says
why. A file that doesn't parse shows a banner naming the line, and a server an agent failed to
start shows the last error each agent reported, until that agent starts it again or reports it
ready.
