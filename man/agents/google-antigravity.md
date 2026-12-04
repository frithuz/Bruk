# Antigravity

The Antigravity module (`bruk.antigravity`) runs the ACP Registry's `antigravity-acp`, Google's
standalone ACP server (not the `agy` CLI).

## Signing in

It signs in with a Google login, whose page Bruk opens in your browser, with Gemini Enterprise or
with Agent Platform; the last two need the Google Cloud project and location on its settings page.
Its sign-in is kept machine-wide in the keychain, shared with other apps that run this server (but
not with the `agy` CLI), so signing out here signs them out too. After you sign in, Bruk keeps the
sign-in method in the server's settings, with the project and location.

The server can't report whether it's signed in, and nothing short of a prompt proves its login (a
later server that can report it is believed). So while a sign-in method is kept, its status is
**Ready** once a run or chat has used the login since Bruk launched or it was signed in, and
**Sign-in unknown** before that, which holds back no run or chat. A session or turn that finds the
login gone (signed out in another app, revoked or deleted) forgets the method, so the status says
it isn't signed in, and fails saying where to sign in again: its run waits at that step and its
chats freeze until it's signed in (see [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)).
Only the server's own sign-in error counts: an MCP server's error passed on in the reply, however
it's worded, forgets nothing.

## Sessions

Antigravity runs with a private `GEMINI_HOME` in its module's data folder, so your `~/.gemini`
settings, global MCP servers, hooks and trust list stay out. Bruk lists every folder a session works
in as untrusted, so a repository's own hooks never run. Each session gets the project's
[MCP servers](mcp-servers.md) and Bruk's instructions from Bruk (the server never reads
`.agents/mcp_config.json`), and runs in the server's `default` mode for read-only and workspace write,
or `yolo` for full access, never `auto_edit`. The model and thinking level are set for each session.

The server reads the repository's `AGENTS.md` and `GEMINI.md` itself, whatever the step's or chat's
Bruk agent says: Bruk can't keep them out, and a session whose Bruk agent leaves the repository's
instructions out says it has them anyway.

Each session writes `skills/system/run-workflow/SKILL.md` where it works, in a worktree or in your
own checkout alike, and Bruk keeps it out of git. It adds the file to the repository's exclude file
(`.git/info/exclude`, which its worktrees share) under a comment saying Bruk added it, that
Antigravity writes it and why, and deletes it from your own checkout once the last Antigravity
session using the folder has closed: a chat, a step and their subagents can share the folder, so
one ending doesn't delete it while another still works there. A worktree keeps the file, hidden,
until the worktree goes. In a folder without git, Bruk only deletes the file afterwards. If the
repository tracks a file at exactly that path, Antigravity would overwrite it, so a step or chat turn
there doesn't start, and says why: move or rename that file to use Antigravity there.
Antigravity's harness also writes `~/.gemini/antigravity/bin/`.

## Sandbox

Antigravity has no read-only mode or command sandbox. In read-only steps and chats Bruk refuses its
edits and commands, and checks the workspace after each turn, whether the turn finished, failed, was
stopped or timed out. It puts back what changed anyway and says so in the step's transcript or the
chat, naming the files, and a step or turn that would have finished fails. The check covers:

- every file `git status` shows: changed, new, deleted and staged files, keeping any uncommitted
  work that was there before;
- the files Antigravity's tool calls named, as they were when a tool call first named them, even
  files git ignores and files outside the repository;
- commits made on top of where the step or chat started, on the branch it started on: Bruk moves
  the branch back where it was, keeping what was staged, and puts the files back as above.

It doesn't cover other writes to ignored files or to paths outside the repository, such as a file a
command or an MCP tool wrote that no tool call named: keeping a copy of every ignored folder, such
as dependencies, would cost too much. Nor does it undo another branch checked out, or a branch's
history rewritten: a workflow run is held at that step, saying what moved, for you to put the
checkout back and retry the step (see
[Held runs](../workflows/held-runs.md#read-only-steps-that-move-their-checkout)), and a chat's
reply fails, saying what moved.

A read-only subagent works in a throwaway copy of the working
directory instead, so nothing it writes reaches the working directory and nothing it does can undo
the work of the step, the chat or their other subagents (see
[Subagents](subagents.md#read-only-subagents-on-antigravity)). Every command it asks to run counts as leaving the sandbox,
which the project's sandbox-escape policy decides in workspace-write steps and chats: under the
default policy it can't run commands there, and its session says so when it starts (see
[Network access and sandbox escapes](network-and-sandbox.md)). A command you allow, and any command
in full access, runs with your full access to this Mac. Its settings page says all of this.

## MCP servers

Antigravity asks before each call to an MCP server's tool, except in full access, and says which
tool it is, so Bruk holds it to the agent's tool lists the same way as Claude (see
[MCP servers](mcp-servers.md)). In full access it doesn't ask, so rules about some of a server's
tools don't hold it there.

An MCP server that fails to start fails the whole turn, naming the server, so Bruk offers to start
without it.

## Cost

Antigravity reports tokens but no cost, so Bruk works the cost out from its price list and marks it
an estimate (see [Costs and budgets](../costs/README.md)).
