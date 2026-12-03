# Chats

Next to workflows, each project has **Chats**: open-ended conversations with one of its agents
(sidebar › project › Chats, or File › New Chat, ⌘T). A new chat picks a provider (one of the
agents added in Settings › Providers whose module is on in Preferences › Modules; with none added, it says to add one, and when every added agent's module is turned off, it says to turn one on), an optional agent from the project's `.agents/bruk` catalog,
what the agent may do (Read-only, Workspace write, Full access; changeable later), and where it
works:

- **Project checkout**: the agent works in your checkout, next to your own edits.
- **New worktree** (git projects): the first message creates a worktree in
  `chats/<chat-id>/worktree` on a new branch from `HEAD`, named after the message
  (`<branch prefix>chat-<title>`). The checkout is left alone. Deleting the chat removes the worktree,
  including uncommitted changes; the branch and its commits stay.

See [Worktrees and changes](worktrees.md) for the Changes drawer, pruning merged worktrees and
archiving chats.

A model picked for a new chat goes only to the agent it was picked for: once the new chat's agent
changes, whether another one is picked or not (its module turned off in Preferences › Modules, the
agent removed in Settings › Providers, a project with another default agent selected), the model
goes back to Default, and stays there when that agent comes back.

## Messages

Each message runs one turn of the chat's agent through its agent module. The message opens a
session through the module host, which closes it when the reply ends: a new one for the chat's
first message, and the chat's own session reopened without replaying it after that
(`session/resume`, with the chat's model, effort and access applied again), so the agent keeps
the whole conversation. Turns get the same context as workflow steps: the chat's agent
instructions and the skills it declares, the repository's `CLAUDE.md` or
`AGENTS.md` (unless the agent leaves them out), the project's MCP servers and the "Agent and
steps" secrets. The [subagents](../agents/subagents.md) the chat's agent declares don't enter its
context: it gets a tool to start each, described by the subagent's `description`, and hands them
work. Each runs in a session of its own with no more access than the chat's, shows in the reply as
a folded line that opens to what it did and its report, and up to Project Settings' **Subagents at
once** (or Preferences') run at the same time. The host answers the agent's permission requests
from the chat's access and the project's network policy; a question that policy leaves to you shows in the
reply with **Allow Once** and **Deny**, naming the subagent when one of them asks (see
[Network access and sandbox escapes](../agents/network-and-sandbox.md)).
Replies stream in as Markdown. Each tool call and each bit of the agent's thinking is a folded
line in the transcript; opening it shows the whole command or input and everything the tool gave
back, so every step can be audited (output past 256K characters keeps its start and end).
Transcripts are kept in `bruk.db`.

While it replies, the composer takes more messages: an agent that can be steered (Claude) gets
them in the running turn, and otherwise they're sent as the next message once the reply ends
(after Stop, the chat lists the ones the agent never got). Stop ends the turn's subagents, then
cancels the turn, and the host stops the agent's processes if it hasn't ended a few seconds later;
subagents still running when a reply ends are stopped with it. A reply whose agent sends nothing
(no reply, thought, tool call, plan or usage report) for the project's **Step timeout** (Project
Settings › Agents & limits, 30 minutes unless changed) is stopped the same way, and the chat says
so: "Claude sent nothing for 30 minutes, so Bruk stopped this reply." Time a question waits for
your answer doesn't count, and what the chat's subagents do counts as its own. What the reply used
still counts, and your next message carries on the same conversation. A chat whose agent's module
isn't loaded fails, naming the agent. A chat from before agents ran through their modules starts
a new conversation with its next message, and says so: a module can't reopen a session its
agent's CLI started.

## Attachments

Drop files on the chat, paste them into the composer (a screenshot, or files
copied in Finder), or pick them with the paper clip. Any file up to 100 MB can go with a message.
When it's sent, each file is copied into `chats/<chat-id>/attachments/`, so the chat keeps its
own copy, deleted along with the chat. The message lists every attachment's path, and each file
goes with it in the form the agent takes: an image up to 3.75 MB inline when it takes images, a
text file up to 64 KB as its contents when it takes embedded resources, and otherwise a link to
the file. An agent that takes extra folders also gets the attachments folder as one.

## Context window

The agent's **context window**, and each turn's tokens, cost, and whether that cost is an
estimate, come from the agent's own usage reports (or, for an agent that reports only tokens,
Bruk's price list), live while a reply runs. A turn's tokens and cost include what its subagents
used, a stopped subagent's too; the context window is the chat agent's own. The header shows how
full the window is, and the Context panel shows it with what the chat has used so far by kind
(input, output, cache reads and cache writes).

Every token and cent a chat uses is recorded per turn and counted on the Dashboard (see
[Costs and budgets](../costs/README.md)).

## Frozen chats

A chat whose agent can't be reached is **Frozen**: its agent isn't added in Settings › Providers
any more, its agent's module is turned off in Preferences › Modules or didn't load, or the
agent's module no longer lists the chat's model (before the module has listed any models, the
model counts as unknown, not gone). A chat whose agent's last check found it signed out or not
installed **Needs sign-in**, and so does one whose message just found its agent signed out: its
reply fails, and Bruk counts the agent as signed out at once and checks it again, so every chat
with that agent freezes and its workflows wait too, without waiting for the check. Only the
agent's own sign-in error counts, not an error that only reads like one (an MCP server's). Either way the chat list and the chat's header say so, the
transcript stays readable, and a banner takes the composer's place saying why, naming the agent
or the model, so nothing is sent. A frozen chat's banner offers what gives it back (adding the
agent again, or Open Modules) and **Start Fresh**: a new chat in the same project with the
chat's access and workspace and an agent that can run, leaving the frozen chat as it is. A chat
that needs sign-in offers only the agent's page in Settings › Providers, where it's signed in or
installed, and opening one checks the agent again, since the last check may be out of date. Each
state clears by itself, even while the chat is open, once access is back, and a new chat whose
agent or model would leave it locked isn't started. While Bruk starts its modules at launch,
chats wait for them rather than freezing.
