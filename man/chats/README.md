# Chats

Each project has **Chats** for open-ended conversations with its agents. Open Chats in the
project's sidebar or choose File › New Chat (⌘T).

**Provider** lists the agents you added in Settings › Providers. Bruk leaves out an agent if
its module is off or failed to load, or its last check found it signed out, missing, still
installing or unable to install. The list updates as checks finish. Agents stay available
while Bruk starts up, before their first check, or if a check fails. You can also pick
[Antigravity](../agents/google-antigravity.md#signing-in) with a saved sign-in method while
its sign-in is still unknown.

Pick **Account** before sending the first message. Bruk uses the project's choice
or the provider default until you choose another [approved account](../agents/accounts.md).
Check the model and effort for that account. The chat and its subagents keep that account
even if defaults change. Start a new chat to use another account.

If no provider is available, the list shows why and where to fix each one. See
[When a message can't be sent](#when-a-message-cant-be-sent).

You can pick a model, an effort level if offered, and an optional agent from the project's
[definitions](../projects/definitions.md). Picking an agent applies its access setting and
selects its provider if available. You can change access later. Choose where the agent works
before sending your first message.

- **Project checkout**: the agent works in your checkout, next to your own edits. A Read-only chat
  on Antigravity, which can't keep itself from writing, works in a throwaway copy of the checkout
  made for each message instead, with your uncommitted changes in it, so nothing it writes reaches
  your files and nothing it does undoes yours (see
  [Antigravity](../agents/google-antigravity.md#sandbox)). The copy is a git worktree, so in a
  project without git, or one with no commit yet, such a chat's messages don't start, and say why.
- **New worktree** (git projects): the first message creates a worktree in
  `chats/<chat-id>/worktree` in the [Bruk folder](../projects/README.md), on a new branch from
  `HEAD` named after the message (`<branch prefix>chat-<title>`, with `-2`, `-3`, … when that
  name is taken). The checkout is left alone. Deleting the chat (which stops it first if it's
  replying) removes the worktree, including uncommitted changes; the branch and its commits stay.
  A worktree with submodules checked out is kept, and the status line says why. A Read-only chat on
  Antigravity works in the worktree, and Bruk puts back what changed there during each reply.

See [Worktrees and changes](worktrees.md) for the Changes drawer, pruning merged worktrees and
archiving chats.

When the provider changes or becomes unavailable, the model goes back to **Default** and
stays there even if the provider comes back.

## Messages

Each message runs one turn of the chat's agent through its agent module. The message opens a
session through the module host, which closes it when the reply ends: a new one for the chat's
first message, and the chat's own session reopened without replaying it after that (with the chat's
model, effort and access applied again), so the agent keeps the whole conversation. Turns get the
same context as workflow steps, including the agent's instructions and declared skills.
Unless the agent opts out, it also gets the repository's [skills](../projects/definitions.md#skills),
settings, hooks and `CLAUDE.md` or `AGENTS.md`. See [What an agent sees](../agents/README.md#what-an-agent-sees).
The chat also gets the project's variables
and "Agent and steps" secrets, and the servers in the repository's MCP file that the chat's agent
allows: only those its `mcp:` list names when it names any, and not those its tool lists rule out
(a server the list names counts as allowed, though a deny rule still keeps it out, and the chat
says so).

In a **Read-only** chat, you can look up an issue without granting workspace write access.
Choose **Review tools** in **Project Settings › MCP servers** to
[trust the server and classify its tools](../agents/mcp-servers.md#read-only-chats).
This works without an agent or an `mcp:` list. Trusted reads run immediately. You can
[let a selected agent make specific changes without asking](../agents/mcp-servers.md#allow-changes-for-one-agent).
For other enabled changes, the reply shows the server, tool, target and proposed change
with sensitive values hidden. **Allow Once** lets just that call run. Repeats need a new approval.
**Deny**, Stop or no answer prevents the change. Bruk blocks unidentified or unclassified tools
and enforces your agent's tool restrictions. The workspace stays read-only.

The agent reports [server failures](../agents/mcp-servers.md#when-a-server-doesnt-work) once
the session is open, usually as the reply starts. A server the
chat left out with **Start Without It** or **Leave It Out** stays out of its later turns; the chat
lists those servers over its composer, each with **Add Back**, which starts it again from the next
message.

The [subagents](../agents/subagents.md) the chat's agent declares don't enter its context: it gets
a tool to start each, described by the subagent's `description`, and hands them work. Each runs in
a session of its own with no more access than the chat's, shows in the reply as a folded line that
opens to what it did and its report, and up to **Subagents at once** (Project Settings › Agents &
limits, else Settings › General, 4 unless changed) run at the same time. The host answers the
agent's permission requests from the chat's access, its agent's tool lists and the project's
network policy; a question that policy leaves to you shows in the reply with **Allow Once** and
**Deny**, naming the subagent when one of them asks, and is denied if you don't answer in time (see
[Network access and sandbox escapes](../agents/network-and-sandbox.md)). Replies stream in as
Markdown. Each tool call and each bit of the agent's thinking is a folded line in the transcript;
opening it shows the whole command or input and everything the tool gave back, so every step can be
audited (input or output past 256K characters keeps its start and end). Transcripts are kept in
`bruk.db`.

[Pause All Work](../workflows/held-runs.md#pausing-work) in the Inbox or menu bar
also covers chats. A reply may keep going until the agent reaches a safe stopping
point. Wait for Bruk to confirm it is safe to quit. **Resume All Work** lets saved
turns continue and releases messages still waiting to be sent. If a saved turn can't
continue, because its session doesn't open in time, its sign-in is refused or an MCP
server fails, **Try Again** or **Start Without It** picks the reply up where it stopped.
Your message isn't sent twice. Sending a new message instead gives up on that reply.

While it replies, the composer takes more messages: an agent that can be steered (Claude and Codex)
gets them in the running turn, and otherwise they're sent together as the next message once the
reply ends (after Stop or a failed reply, or when the chat can't be sent to by then, the chat lists
the ones the agent never got). Stop ends the turn's subagents, then cancels the turn, and the host
stops the agent's processes if it hasn't ended a few seconds later; subagents still running when a
reply ends are stopped with it. A reply whose agent sends nothing (no reply, thought, tool call or
plan: the usage reports agents send with every response don't count) for the project's **Step timeout** (Project Settings › Agents & limits, 30
minutes unless changed) is stopped the same way, and the chat says so: "Claude sent nothing for 30
minutes, so Bruk stopped this reply." Time a question waits for your answer doesn't count, nor, for
up to twice the step timeout, time a command or other tool call runs, so a long test run that says
nothing until it ends doesn't stop the reply, though one that hangs does. What the chat's subagents
do counts as its own, but its agent's waits for them don't, and while they run, nothing else it
sends counts but its own tool calls and questions: a reply whose agent only waits for subagents that
have gone quiet is stopped too, whatever it writes between waits, and the notice names them. What
the reply used still counts, and your next message carries on the same conversation. A message whose session its agent doesn't open within a minute
fails ("Claude didn't open the session within 60 s.") with **Try Again**, which sends it again;
that's never put down to an MCP server, since no agent waits for its servers before it opens a
session. A chat whose agent's module isn't loaded fails, naming the agent.
A chat from before agents ran through their modules starts a new conversation with its next
message, and says so: a module can't reopen a session its agent's CLI started. So does every
message to an agent whose module can't reopen conversations.

## When a message can't be sent

When a message can't go, the reason shows in red under the message box, with what to do about it.
Your message and its files stay in the composer.

When Bruk already knows what would block your message, it disables Send and shows the reason
in the button's tooltip too. Return won't send the message either. Once the cause is fixed,
the reason goes away and you can send.

- If a new chat has no available provider, **Add an Agent** opens Settings › Providers if you
  haven't added any. Otherwise, use the buttons in the Provider list. **Open Modules** opens
  Settings › Modules to check on a disabled or missing module. **Sign In**, **Install** and
  **Show Progress** open the agent's page in Settings › Providers. If a sign-in was refused,
  **Try Again** lets Bruk try it again.
- If the provider no longer offers the selected model, use **Pick a Model** to choose another.
- If Bruk is checking whether the chat's branch merged before pruning its worktree, try again
  in a moment.

The rest shows once you press Send or Return: a file that can't be read or is too large (remove it
to send the message), a chat whose saved messages can't be read, nothing written or attached, or
only files to send while a reply runs, which wait for your next message once the reply ends. The
reason stays until it's dealt with or you change the new chat's choices or the files.

An archived chat, a [frozen chat or one that needs sign-in](#frozen-chats), and one with an
[agent settings change](#agent-settings-changes) to keep or undo have a banner in the composer's
place instead.

## Agent settings changes

A reply that can write (Workspace write or Full access) may change the agents' settings, hooks or
rules in the chat's working directory, which the chat's next message, and every other session
there, would load (see [What an agent sees](../agents/README.md#what-an-agent-sees)). So after each
such reply, however it ended, Bruk compares `.claude/`, `.codex/`, `.agents/`, `.agent/`,
`_agents/`, `_agent/`, `.gemini/` and `.mcp.json` at the top of the working directory with what
they were before it, whether git tracks the files or not, with what the reply's subagents changed
counting as its own. Read-only replies aren't checked.

Bruk checks up to 20,000 files in each settings folder and skips the checkouts under
`.claude/worktrees/`. If a reply pushes a folder past the limit, the next message waits for
review even if the diff is empty. A folder that was already over the limit gets a warning.
Changes beyond the limit stay out of the diff and Undo.

When anything there changed, the reply ends naming the files, and a banner takes the composer's
place, showing how each file changed, until you choose: **Keep** goes on with the change, and
**Undo** puts the files and their permissions back as they were before that reply. Undo reports any
file too large for Bruk to have kept a copy of (over 4 MB). If the original path or contents included
a recognized credential, Bruk keeps no copy of the file, so restore it manually and choose **Keep**.
Recognized credentials are left out of the diff too. Until you choose, the chat waits to
send another message or retry the last one. It lists any messages you sent while the reply ran.
The banner is still there after Bruk restarts.

## Attachments

Drop files on the chat, paste them into the composer (a screenshot, or files
copied in Finder), or pick them with the paper clip. Any file up to 100 MB can go with a message.
When it's sent, each file is copied into `chats/<chat-id>/attachments/`, so the chat keeps its
own copy, deleted along with the chat. The message lists every attachment's path, and each file
goes with it in the form the agent takes: an image up to 3.75 MB inline when it takes images, a
text file up to 64 KB as its contents when it takes embedded resources, and otherwise a link to
the file. An agent that takes extra folders also gets the attachments folder as one.

## Context window

The agent's **context window**, and each turn's tokens, cost, and whether that cost is the agent's
own estimate at API rates, come from the agent's own usage reports, live while a reply runs. An
agent that reports only tokens (Codex, Antigravity) gives its turns tokens and no cost: Bruk keeps
no price list to work one out. The chat's cost then covers only the replies that reported one, and
its header says so ("$0.08 for the replies that reported a cost", or "no cost reported"). A
turn's tokens and cost include what its subagents used, a stopped subagent's too, and what Claude
reported spending after the reply, before its session closed (its own work once the reply was
over, such as a background command finishing); the context window is the chat agent's own. The
header shows how full the window is and the chat's tokens and cost so far, and the Context panel
shows the window with what fills it when the agent says, and what the chat has used so far by kind
(input, output, cache reads and cache writes).

Every token and cent a chat uses is recorded per turn and counted on the Dashboard (see
[Costs](../costs/README.md)).

### MCP servers

Open **Context** and scroll to **MCP servers** to see which servers Bruk offered the chat
agent. **This turn** updates while the agent works. **Last turn** shows what happened in
the previous reply. Opening the panel makes no calls to the servers.

Confirmed servers appear first. **Reported ready** means the agent said the server was ready.
**Tool succeeded** means the agent successfully used a tool on that server. Other tools may
still require permission. **Unconfirmed** means the agent hasn't provided either kind of
evidence. Some agents report only failures, so an unconfirmed server may be working.

**Failed to start** removes the server from the count until the agent reports it ready or
uses a tool successfully. See [server problems and recovery](../agents/mcp-servers.md#when-a-server-doesnt-work).
The count excludes subagent calls and resets at the start of every turn.

## Frozen chats

Check the account named in the chat. If it needs sign-in, open that account in
**Settings › Providers** and sign back in with the same identity. If the project no
longer allows it, check **Project Settings › Providers**. Removing the account leaves
the transcript readable. Adding another account with the same name can't reopen the session.

A chat whose agent can't be reached is **Frozen**: its agent isn't added in Settings › Providers
any more, its agent's module is turned off in Settings › Modules or didn't load, or the
agent's module no longer lists the chat's model (before the module has listed any models, the
model counts as unknown, not gone). A chat whose agent's last check found it signed out, not
installed, still installing or failed to install **Needs sign-in**, and so does one whose message
just found its agent signed out, itself or through one of its subagents: its reply fails (one of
its subagents finding it stops the others and the reply, and the reply's notice names that
subagent), and Bruk counts the account as signed out at once and checks it again, so every chat with
that account freezes and workflows that require it start no new
runs, without waiting for the check. Runs already going stop only once the check finds it signed
out too (see [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)).
Only the agent's own sign-in error counts, not an error that only reads like one (an MCP
server's), nor one signing in won't fix, which fails the reply with the agent's message. A chat
waiting for a sign-in that can't work (Claude through Amazon Bedrock with no region, say) says why
in its banner, as the agent's page does. When the agent's check can't tell whether the login works
(Claude through Amazon Bedrock or Google Vertex AI), a sign-out a reply found stands: the banner
says the agent's sign-in was refused and what to do, and offers **Try Again**, which tries the
agent again and sends the chat's last message again when its reply failed. Either way the chat list and the chat's header say so, the transcript stays readable,
and a banner takes the composer's place saying why, naming the agent or the model, so nothing is
sent. A frozen chat's banner offers what gives it back (adding the agent again, or
**Open Modules**; nothing gives back a model its agent no longer lists) and **Start Fresh**: a new
chat in the same project with the chat's access and workspace and an agent that can run (its own
when it can, else the project's default or the first one added), leaving the frozen chat as it
is. A chat that needs sign-in offers only the agent's page in Settings › Providers (**Sign In**,
**Install** or **Show Progress**), where it's signed in or installed. Opening a chat that needs
sign-in, or one whose model is gone, checks the agent again, since the last check may be out of
date. Each state clears by itself, even while the chat is open, once access is back. A new chat
whose agent or model would leave it locked isn't started, and
[its composer says why](#when-a-message-cant-be-sent). While Bruk starts its modules at launch,
chats wait for them rather than freezing.

A chat saved with an agent id Bruk can't read (one edited by hand in `bruk.db`, say) is listed
all the same, frozen for good: its transcript stays readable, the chat list and its header say
Frozen, and its banner says what's wrong with the id ("Bruk can't read the agent id this chat was
saved with (…), so this chat is read-only") and offers only **Start Fresh**. Archiving the chat, or
anything else that saves it, keeps the id it was saved with.
