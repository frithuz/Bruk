# Costs

Bruk tracks what agents use, not what they may spend: it counts every step's, run's and chat's
tokens, and shows a cost only where the agent or service reports one. It keeps no price list and
sets no spending limits.

See [OpenTelemetry](opentelemetry.md) to send traces or usage metrics to your own collector.
Use the optional [Langfuse module](langfuse.md) to inspect a run or conversation.

## Tokens and cost

Each agent step's and chat turn's tokens, by kind (input, cache reads and writes, output and
reasoning), and its cost come from the agent's own usage reports, a failed turn's included, with
each token counted once (cached tokens apart from the input, reasoning apart from the output). A
step's or chat turn's count includes what its [subagents](../agents/subagents.md) used, a stopped
subagent's too. For each subagent's usage and cost, check its entry in
[Activity](../workflows/following-a-run.md#activity) or open **Technical details**
in the step inspector. A module step that reports what it used of a paid service, such as OpenRouter's
*Model call*, counts toward its run the same way, with the cost the service reported.

Claude reports what a turn cost before its reply ends, and Bruk doesn't wait for more once the
reply is in. What Claude reports spending after a chat's reply, from its own work once the reply
is over (a background command finishing, say), still counts toward that reply when it comes
before the reply's session closes. A step counts what its agent reported by its answer.

When an agent reports tokens but no cost (Codex, Antigravity), or a module step reports tokens
without a cost, its tokens count and its cost stays unknown: Bruk doesn't work one out. The step
shows its tokens and no cost, and adds nothing to its run's cost; a chat reply adds nothing to the
chat's.

## Agents' own estimates

Some of the costs agents report are their own figures at API rates rather than what was billed:
Claude's on any sign-in but an Anthropic Console account or an API key, such as a subscription's
usage, or Claude through Amazon Bedrock or Google Vertex AI. They're marked with a `~` wherever
they show: on the step, in the run's **Run usage** card and footer, in the chat's header and on
the Dashboard. The Run usage card adds "~ Includes an agent's own figures at API rates rather than
what was billed."

## What a total covers

A run's cost adds up what its steps reported, and a chat's what its replies reported. When some of
them reported tokens without a cost, the total covers only the others, and says so:

- the run's footer reads "Reported cost $0.41", and its Run usage card adds "Covers only the steps
  whose agent or service reported a cost." When no step reported one, they say "No cost reported"
  and "No step's agent or service reported a cost, so only tokens are counted."
- the chat's header reads "$0.08 for the replies that reported a cost", or "no cost reported".
- the Dashboard's **Reported cost** card reads "Only what reported one", and its footnote adds
  "Costs cover only the runs and chats whose agents reported one."

## No spending limits

A run goes on whatever its steps cost: nothing waits for approval over what was spent, and Retry
Step runs a held step again straight away. Limits a provider sets, such as an OpenRouter key's own
limit, still apply. The step timeout (Project Settings › Agents & limits) stops a step that goes
quiet, though not one that keeps working or runs a long command (for up to twice the timeout). An
agent that only waits for subagents that have gone quiet counts as quiet, however often it waits and
whatever it writes between waits, so a subagent that hangs doesn't keep its step paying for a model
call every wait. Usage reports don't count as activity either.

Projects saved while Bruk had a per-run budget, a monthly budget and "Pause run when per-run
budget reaches 100%" still load, and those settings are ignored. Runs and chats recorded then keep
the costs they showed, Bruk's own estimates for Codex and Antigravity included, marked `~`; a run
saved with a budget loads without it.

## The Dashboard

**Current work** shows what's happening now across active projects. Select a project in the
toolbar to narrow both current work and usage. Changing the week or month affects only
**Usage and history**.

Each run or chat counts once. When the list is long, choose **Show all** to see the rest.
If a run has several requests, select the one you want to open in the Inbox. A step waiting
for setup opens directly on that step, even if another step is running. Select a run or chat
to open it directly. Press ⇧⌘D to return to the Dashboard with the same project and period
selected.

- **Needs attention** includes questions, permission requests, setup problems, paused or held
  work and interrupted runs. These take priority over reviews. Open an interrupted run to check
  its saved work before continuing.
- **Ready for review** counts runs waiting only for review. Two pending reviews on one run
  give you two decisions and count as one run.
- **Running** counts runs and chat replies working without a pending decision.
- **Failed** shows a workflow's latest attempt for each issue or pull request if it failed.
  Runs without a work item are grouped by workflow within the project. Starting another attempt
  replaces the failure here. A chat appears here if its latest reply failed. Stopped work and
  archived chats stay out of current work.

### Usage and history

Every token and cent a chat uses is recorded per turn and counted on the **Dashboard** next to
workflow runs, even after the chat is deleted, together with whether its cost was an agent's own
estimate and whether some of its tokens came without a cost. Select an entry in **Highest token
runs & chats** to open it. A deleted chat keeps its usage figures but has no transcript to open.

The Dashboard's cards are **Work items processed**, **Pull requests merged**, **Runs**, **Tokens used**,
**Reported cost** (what runs and chats reported, agents' estimates included, with what was billed
under it) and **Agent working time**; below them come tokens per day, by project and by provider,
the projects worked on, the runs and chats that used the most tokens, how long agents waited on
you, and suggestions under **Worth a look**. The footnote under the providers says "Billed leaves
out the costs agents worked out at API rates themselves, which are marked ~."

Usage covers one week (Monday to Sunday) or one month at a time by the local calendar,
back to the earliest recorded activity. A run counts in the period it started in and a chat turn
in the one it was recorded in. Select a project to see its own totals and waiting times. Under
**Worth a look**, select a failed or stopped run to open it.

**Work items processed** counts each issue or pull request with at least one successful run in
the selected period. Repeated successes and later failures leave the count at one. Items with
the same number count separately across projects, sources and kinds. Closing an item in the
tracker has no effect on the count. The **Runs** card includes all runs, including ad hoc runs.

**Pull requests merged** counts pull requests Bruk has synced and the tracker has confirmed
as merged, using the merge date. Opening a pull request, closing it without merging or finishing
a workflow leaves the count unchanged. If two projects track the same repository and pull request,
it appears in both rows and counts once in the workspace total. A `+` marks a partial count,
such as while a pull request closed without merging waits to be
[checked again](../projects/issues.md#worked-on-and-done).
A dash means Bruk lacks enough sync history to give a count.

Each workflow review, permission prompt or round of questions counts once in the period when
Bruk asked, whether you answer in Inbox or in the run. Answering next week updates this week's
figures. The median includes answered requests only. The longest wait and total time waiting
also include requests that timed out. Requests still waiting or withdrawn count as unanswered
and contribute no duration. Bruk flags incomplete history and shows a dash for a waiting time
it can't measure.
