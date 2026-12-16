# Antigravity

Bruk installs Google’s Antigravity CLI and runs it as `agy acp`. Choose **Settings › Providers ›
Antigravity › Download and Install**. Bruk checks the archive against Google’s SHA-512 digest.
Updates, pins and rollbacks apply to the CLI versions installed by Bruk.

If you used the standalone ACP server, install the CLI from the same provider page. Bruk keeps
the provider ID and the private Gemini folder. When you reopen an older chat, the CLI can import
its conversation by session ID.

## Signing in

In Bruk or a named Bruk Dev profile, choose **Use Antigravity CLI login** if you already use
a Google login with the CLI. This selects the method for this profile. The CLI manages the
account in the Keychain, and other profiles and apps can use it too. A fresh Bruk Dev session
can install Antigravity but needs a named profile to use that shared account.

Antigravity supports one shared account. Use it for chats and manual runs. A workflow
that can use Antigravity [waits for a manual start](accounts.md#repair-automatic-starts).

To sign in again, use **Sign In** on the provider page to choose a Google login, Gemini Enterprise or Agent
Platform. For Enterprise and Agent Platform, enter the Google Cloud project and location on
that page. The CLI keeps its method and cloud settings under `antigravity-cli/settings.json` in
Bruk’s private Gemini folder. **Sign Out** asks you to confirm because it can sign out every
app and profile sharing that CLI login. To disconnect only this profile, remove Antigravity
from Settings › Providers. Removing the agent or resetting Bruk leaves the shared account
signed in. The previous standalone server used its own login.

A successful turn proves the login for this launch of Bruk. Until then a saved sign-in method
can show **Sign-in unknown**. If a session reports that its login is gone, Bruk holds the step
or freezes the chat until you sign in again.

## Sessions

Each session uses its own process and shares Bruk’s private Gemini folder for settings and
conversation history. Workspace-write and full-access sessions can run repository hooks when
the Bruk agent includes repository instructions. Read-only sessions cannot read hook
definitions. A session that leaves repository instructions out also loses access to repository
customization folders, `AGENTS.md` and `GEMINI.md`. These macOS file restrictions apply to the
CLI and its children throughout the session, including in attachment directories. Opening a
session leaves the checkout’s stored trust decision alone.

Bruk passes the selected MCP servers over ACP. The session’s file restrictions also prevent
the CLI and its children from reading workspace MCP configuration and workspace plugins directly.
The CLI uses its default permission mode. Full access starts the CLI with automatic approvals.

## Models and thinking levels

Once a sign-in method is saved, Bruk reads the models and thinking levels from a CLI session.
The choices depend on the account and model. Existing steps and chats keep their saved
preferences. See [Models and effort](README.md#models-and-effort).

## Sandbox

Bruk keeps its read-only workspace protections when running the CLI. In read-only steps and chats Bruk refuses its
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

Antigravity CLI supports stdio and HTTP MCP servers. Bruk starts a CLI worker per session,
including for HTTP connections.

## Failed turns

When the CLI reports a failed turn, Bruk shows the error on the step or chat. A failed turn
does not prove the login. If the CLI identifies a session MCP server that failed to start,
Bruk can offer **Start Without It**.

## Cost

Antigravity reports tokens but no cost, so its steps and chat replies show their tokens and no cost,
and a run's or chat's cost covers only what reported one (see [Costs](../costs/README.md)).
