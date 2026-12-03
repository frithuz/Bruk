# MCP servers

Workflow steps and chats get MCP servers from one place: the repository's MCP file,
`.agents/mcp_config.json`, or `.mcp.json` when that file doesn't exist (never both). The
format is the usual `mcpServers` object; remote servers can give their address as `url`,
`serverUrl` or `httpUrl`. Bruk keeps no servers of its own and there's nothing to approve:
every server in the file loads, except those marked `"disabled": true`. Put secrets in as
`${VAR}`; values never land in a file or an argument.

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

**Secrets.** Bruk fills `${VAR}` from the agent's environment: the project's variables and its
"Agent and steps" secrets (Project Settings › Environment & Secrets, and app secrets shared with
the project). The agent can read those too; Bruk keeps no secrets that only MCP servers get. A
server that needs credentials the agent shouldn't see should use the agent's own sign-in for it
instead. Secrets saved as "MCP servers only" before that option was removed stay stored but
reach nothing: Bruk lists them once in the Inbox, and each one's secret screen can switch it to
"Agent and steps".

**Narrowing.** An agent or step can name the servers it needs (`mcp: [linear]`); it then gets
only those, the agent's and the step's lists together, and each of them has to work.

**Tool lists.** An agent's tool allow list (`tools.allow`) leaves out the servers it doesn't
mention (`mcp__linear`), unless something names them. The built-in agents' allow lists mention no
servers, so a step with one of them and no `mcp:` list gets no servers. A server the agent's or
step's `mcp:` list names counts as allowed whatever the allow list says: it starts, and the agent
may use its tools. So `agent: implementer` with `mcp: [linear]` gets Linear. Two rules still
apply to a named server: a deny rule about the whole server (`mcp__linear` or `mcp__linear__*`
under `tools.deny`) keeps it out, and an allow list that mentions some of its tools
(`mcp__linear__get_issue`) allows only those. When an allow list leaves a server out, the step's
transcript or the chat says which servers the session started without.

**Read-only steps and chats** only get the servers their agent or step names, and none without
an `mcp:` list: MCP tools can change things, and not every agent asks before calling one. The
session says which servers it started without. To use a server in a read-only step, name it in
the step's or its agent's `mcp:` list. A read-only chat uses its agent's list.

```yaml
nodes:
  - kind: agent_task
    id: triage
    name: Triage
    prompt: Triage the issue.
    mcp:
      - linear
```

**When a server doesn't work**, Bruk says so before the agent starts if it can tell (an invalid
file, a `${VAR}` that isn't set, a server a step names that the file doesn't have), and
afterwards from what the agent reports. Either way the step or chat shows a banner, the
Inbox gets a **Setup** item with a button to the fix, and macOS shows a notification. The item
clears once the server starts. A server an agent or step names stops the work when it fails;
otherwise the agent carries on without it.

**Start without it.** A server an agent couldn't start that stops the work (one an agent or
step names, or one that keeps its whole session from starting, as with Antigravity) can be left
out instead. So can a server that holds up a session's start. When a session doesn't open in
time, Bruk names the servers the agent hadn't yet reported as started or failed: when only one is
left, it is what holds the session up; when several are, any of them may be, and the banners say
so. An agent that reports the servers that came up narrows them down. A session gets at least a
minute to open, or longer when its agent waits longer for each server (the MCP start timeout on
Claude's settings page, plus 30 seconds), so a server isn't blamed while the agent may still be
waiting for it.

A workflow step waits, paused, with **Start Without It** for one server, or a **Start Without
'…'** button for each and **Start Without All of Them** when there are several, and **Stop
Run**. Starting without one server lets you find the one at fault without losing the others: if
the session is still held up, the step waits again, naming what's left. A chat's red banner for
each server has **Start Without It**, which leaves that server out of the chat from then on and
sends the message again, and **Start Without All of Them** when other servers stopped the same
message; when the agent went on without a server, **Leave It Out** keeps the chat's later turns
from waiting for it. A server an agent can't reach over its transport (Codex and SSE servers) is
reported the same way before the agent starts, and only that server is left out.

**A session that doesn't open in time** once every server has started or failed blames no
server: the step waits with **Try Again** and **Stop Run** ("Claude didn't open the session
within 60 s"), and the chat's error has **Try Again**, which sends the message again.

**Project Settings › MCP servers** shows the file as the project's checkout has it, read-only,
with an **Open** button that opens it in your editor: each server's command and arguments or
URL, its env variables or headers by name (with values only where they use `${VAR}`, since
others may be tokens), and whether it's disabled. A file that doesn't parse shows a banner
naming the line, and a server an agent failed to start shows the last error each agent
reported, until that agent starts it again or reports it ready.

Every agent gets the servers in its session, with each `${VAR}` already filled in from its
environment (in a server's command and URL as in its arguments, env variables and headers), so
all three agents get the same servers whichever file they came from; none of them reads the MCP
file itself.
