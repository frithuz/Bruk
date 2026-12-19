# Network access and sandbox escapes

A workspace-write step or chat can ask for more than its sandbox gives: Claude's command sandbox
asks before a command first reaches a host, and Codex asks to run a command outside its sandbox
when the sandbox blocked it (network access, or a write outside the workspace). Approving a Codex
escalation runs the command with **no sandbox at all**, not just with the access it lacked.
Bruk treats each Antigravity CLI command request as a sandbox escape. An approved command
runs with your Mac account’s permissions and the session’s file-access restrictions. Under the default policy it
can't run commands in a workspace-write step, and its session says so when it starts. Codex's own
`network_access` and `writable_roots` settings no longer apply: a Codex command that needs the
network asks to leave the sandbox like any other. A call to an MCP server's tool is never a command
outside the sandbox, though Codex asks about it the same way: the agent's tool lists decide it (see
[MCP servers](mcp-servers.md)). **Project Settings › Agents & limits › Network & sandbox escapes**
decides what Bruk does:

- **Other hosts**: a host the sandbox asks to reach is reached without asking when it's one of the
  project's **trusted hosts** (a name like `registry.npmjs.org`, or `*.example.com` for every
  name under one but not `example.com` itself); only Claude's sandbox names the host it wants. Any
  other host is denied (**Deny**, the default) or asked about (**Ask me**).
- **Commands outside the sandbox**: **Deny** (the default) or **Ask me**. The same setting decides
  Codex's edits to the folders its sandbox protects (`.codex`, `.agents` and `.git`), in every
  mode but read-only, full access included (see [Codex](openai-codex.md#sandbox)).
- **Answer within**: how long a question waits (10 minutes unless changed, from 1 minute to 2
  hours) before it's denied.

A question for a workflow step goes to the Inbox, with a notification, and the step waits for it;
one for a chat shows in the reply. Both show the host, or the whole command with a warning that
allowing it removes the sandbox for that command, and offer only **Allow Once** and **Deny**: Bruk
never offers or picks an agent's "allow always" options (Codex's "don't ask again" and command
rules included), and doesn't ask about a request whose agent offers nothing else. Each question
has an id of its own, so an answer left over from another one can't decide it, and an answer that
comes after its wait ran out, or after Stop, changes nothing. A denied request is refused as any
other; Codex, whose turn ends when it's refused, is told to carry on without it, up to three times a
turn, and a fourth refusal fails the step or reply. Read-only steps and chats deny both network
requests and sandbox escapes. [MCP changes in read-only chats](mcp-servers.md#read-only-chats)
have their own approval. Full access allows both network requests and sandbox escapes.

## The repository's hooks

Every session loads the repository's own settings unless its Bruk agent leaves them out (see
[What an agent sees](README.md#what-an-agent-sees)), and Claude's and Antigravity's hooks among them
are the repository's own code. They never run in a read-only step, chat or subagent, so a read-only
session can't change anything through them. In workspace write and full access they run outside the
sandbox and without asking you or Bruk, and a Claude hook for `PreToolUse` or `PermissionRequest`
can approve a tool call before Bruk is asked: one that allows a web fetch or another server's MCP
tool skips the questions this page describes, though the agent's tool lists still rule out what
they deny. Validate in the workflow editor warns about the Claude steps that would run hooks that
can approve tool calls or run commands, naming the settings files they're in, and each such session
says so as it starts (see [Claude](anthropic-claude.md#sessions)). Antigravity's hooks can block a
tool call but never approve one, and Codex doesn't run the repository's hooks. Codex's rules
(`.codex/rules`) can let it run a command outside its sandbox without asking, though, in a read-only
session too, and Bruk can't keep them out of any session: a session whose repository has them says
so (see [Codex](openai-codex.md#sessions)).

## Read-only on Antigravity

Claude and Codex keep a read-only step or chat from changing anything themselves, short of the
repository's Codex rules (above). Antigravity doesn't, so Bruk refuses its edits and commands, and
keeps what it writes anyway from your files. A read-only chat in your project checkout, a read-only
step of a run without isolated worktrees, a step in a parallel read-only lane, and a read-only
subagent each work in a throwaway copy of their folder. Bruk makes the copy as the session opens
and removes it as the session closes (or the next time Bruk launches, after a crash), so nothing
they write reaches the shared folder. The copy is a git worktree, so outside git, or in a repository
with no commit yet, they don't start. A read-only step or chat with an isolated worktree to itself
works there, and after each turn Bruk puts back what changed: what `git status`
shows, the files its tool calls named (even ignored ones and ones outside the repository), and
commits made on top of where the step or chat started. Other writes to ignored files or to paths
outside the repository aren't checked there, and another branch checked out holds the run, or fails
the chat's reply, rather than being undone. See [Antigravity](google-antigravity.md#sandbox).
