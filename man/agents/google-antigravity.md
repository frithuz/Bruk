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
**Sign-in unknown** before that, which holds back no run or chat. **Sign Out** warns that it signs
the other apps out too, whichever of the two it shows. A session or turn that finds the login gone
(signed out in another app, revoked or deleted) forgets the method, so the status says it isn't
signed in, and fails saying where to sign in again: its run waits at that step and its chats freeze
until it's signed in (see [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)).
A login revoked during a turn counts too: the server ends the turn as if it had worked, with its
error saying it couldn't get a token, or Google's words for a login that isn't valid, as the
reply's last message (see [Failed turns](#failed-turns)). A sign-in
or sign-out made while a session was open is kept: only the login that session had is forgotten.

Only what signing in fixes counts as signed out: the server's sign-in error for a login that's gone,
onboarding that failed, or no sign-in method chosen. A Gemini Enterprise licence that can't be had
(the network failing included) or a problem with the server's settings fails the step or reply
with the server's message instead, and forgets nothing. Nor does an MCP server's error passed on in
the reply, however it's worded.

A session never opens your browser. When the server can't refresh its login, it starts a Google
sign-in by itself and waits up to five minutes for it, so Bruk runs sessions with `BROWSER` set to
`/usr/bin/true` (which commands Antigravity runs see too), stops the server as soon as it starts
one, and the step or reply waits as Needs sign-in, as for a login that's gone. Sign in again on
Antigravity's page in Settings › Providers.

## Sessions

Antigravity runs with a private `GEMINI_HOME` in its module's data folder, so your `~/.gemini`
settings, global MCP servers, hooks and trust list stay out. Bruk lists every folder a session works
in as trusted, so the repository's own hooks (`.agents/hooks.json`) run, and the server never stops
to ask whether to trust them. They run in workspace write and full access, outside Bruk's permission
questions; they can block a tool call, never approve one. A read-only step, chat or subagent runs
none of them: Bruk lists the folder it works in as untrusted, and leaves the other folders' entries
as they are, so a session that can write in your checkout meanwhile keeps its hooks. A step or chat
whose Bruk agent sets `include_repo_instructions: false` lists all its folders as untrusted, so the
hooks don't run in any mode. A throwaway copy's entry (see [Sandbox](#sandbox)) goes
with the copy, and entries for folders that no longer exist go when Bruk launches. Each session
gets the project's
[MCP servers](mcp-servers.md) and Bruk's instructions from Bruk (the server never reads
`.agents/mcp_config.json`), and runs in the server's `default` mode for read-only and workspace write,
or `yolo` for full access, never `auto_edit`. The model and thinking level are set for each session.

## Models and thinking levels

The models and thinking levels depend on how Antigravity is signed in. With a Google login, Google
decides which models you get, and the thinking levels are `low`, `medium`, `high`, `xhigh` and
`max`. With an API key or Agent Platform, the server has a fixed list, whose highest level is
`extra_high`. Once a sign-in method is kept, each check opens a session to read them (with
`BROWSER` set to `/usr/bin/true`, as a session's is, and stopped should the server start a
sign-in by itself), so the settings page, the pickers and Validate offer what your sign-in does
(see [Models and effort](README.md#models-and-effort)). Until then they're the API key's list. A
step's or chat's thinking level goes to the server as the session writes it: `xhigh` or
`extra_high`, whichever it lists. A thinking level saved on the settings page that your sign-in's
list doesn't have stays saved, and the page says which level sessions use instead; signing in the
other way again makes it one of the choices again.

The server reads the repository's `AGENTS.md` and `GEMINI.md` itself, whatever the step's or chat's
Bruk agent says: Bruk can't keep them out, and a session whose Bruk agent leaves the repository's
instructions out says it has them anyway.

Each session writes `skills/system/run-workflow/SKILL.md` where it works, in a worktree or in your
own checkout alike, and Bruk keeps it out of git. It adds the file to the repository's exclude file
(`.git/info/exclude`, which its worktrees share) under a comment saying Bruk added it, that
Antigravity writes it and why, and deletes it from your own checkout once the last Antigravity
session using the folder has closed: a chat, a step and their subagents can share the folder, so
one ending doesn't delete it while another still works there. A worktree keeps the file, hidden,
until the worktree goes. In a folder without git, where only steps and chats that can write work
(see [Sandbox](#sandbox)), Bruk only deletes the file afterwards. If the repository tracks a file
at exactly that path, Antigravity would overwrite it, so a step or chat turn there doesn't start,
and says why: move or rename that file to use Antigravity there.
Antigravity's harness also writes `~/.gemini/antigravity/bin/`.

## Sandbox

Antigravity has no read-only mode or command sandbox. In read-only steps and chats Bruk refuses its
edits and commands, and since not every write asks first, it keeps what Antigravity writes anyway
from your files in one of two ways.

**In a throwaway copy.** Bruk makes a copy for a read-only chat in your project checkout, a
read-only step of a run without isolated worktrees, and every
[read-only subagent](subagents.md#read-only-subagents-on-antigravity). Each Antigravity step in a
parallel read-only lane also gets its own copy of the folder its lane shares, including when that
folder belongs to the run or to an enclosing writing lane. Bruk makes the copy as the session
opens, so each message of a chat gets a fresh one, with what you did since the last: a worktree at
the commit checked out there, with your uncommitted and untracked changes copied in, and each
checked-out submodule as a worktree of the submodule at the commit checked out there, with its
changes (nothing is fetched). Files git ignores, such as dependencies or a `.env` file, aren't
copied, so the session doesn't see them. Whatever Antigravity writes or commits stays in the copy:
nothing it does reaches your checkout or undoes what you or other sessions do there meanwhile, so
there's nothing to check or put back, and the step or reply doesn't fail for writing. Paths into
your folder in its prompt are given to it as the copy's, and what it shows and says names your
folder's paths. The copy is a worktree, so these sessions need a git repository with at least one
commit: in a repository with no commit yet, or a folder outside git, a read-only step, chat message
or subagent without a worktree of its own doesn't start, and says why. Steps and chats that can
write work there.

The copy goes when the session closes: at the end of the step or the chat's reply, when Bruk gives
up on a subagent that won't stop, and when Bruk quits, which waits a few seconds at most for it. A
copy left behind, by a Bruk that crashed or didn't get to remove it, is removed the next time Bruk
launches, with git's record of its worktree. Copies are kept in `bruk-copies` in the system's
temporary folder.

**Checked afterwards.** In a run with isolated worktrees, Bruk checks a read-only step after its
turn when the step has the run's worktree or a writing lane's worktree to itself. It also checks
a read-only chat in its own worktree. Whether the turn finished, failed, was stopped or timed out,
Bruk puts back what changed and names the files in the step's transcript or the chat. A step or
turn that would have finished fails. The check covers:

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

Every command Antigravity asks to run counts as leaving the sandbox, which the project's
sandbox-escape policy decides in workspace-write steps and chats: under the default policy it can't
run commands there, and its session says so when it starts (see
[Network access and sandbox escapes](network-and-sandbox.md)). A command you allow, and any command
in full access, runs with your full access to this Mac. Its settings page says all of this.

## MCP servers

Antigravity asks before each call to an MCP server's tool, except in full access, and says which
tool it is, so Bruk holds it to the agent's tool lists the same way as Claude (see
[MCP servers](mcp-servers.md)). In full access it doesn't ask, so rules about some of a server's
tools don't hold it there.

Antigravity starts the session's MCP servers at its first turn, not when the session opens. One
that fails to start fails the whole turn, naming the server, so Bruk offers to start without it.

## Failed turns

When a turn fails, the server doesn't report an error: it ends the turn as if it had worked, with
its error as the reply's last message (`Agent execution error: …`, Google's own error message, or
`Usage Limit Reached …`), and logs that the turn failed. Bruk takes that message for the turn's
error, not part of its reply: the step fails with it as the reason, so the next step doesn't run
on it, and a chat shows it as the reply's error. What the model said before it stays. A usage limit
fails the step or reply like any other error, and a login gone mid-turn holds the run as Needs
sign-in, or freezes the chat (see [Signing in](#signing-in)). None of these turns counts as using
the login.

The same words in the model's reply are only a reply: Bruk takes them for the server's error only
when they end the turn and the server logged that the turn failed, so a reply that quotes Google's
error, even as its first words, signs nothing out. A reply that ends with words like the server's
reaches the step or chat a moment later, while Bruk checks.

## Cost

Antigravity reports tokens but no cost, so its steps and chat replies show their tokens and no cost,
and a run's or chat's cost covers only what reported one (see [Costs](../costs/README.md)).
