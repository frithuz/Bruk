# Costs and budgets

## Tokens and cost

Each agent step's and chat turn's tokens and cost, and whether that cost is an estimate, come from
the agent's own usage reports, a failed turn's included, with each token counted once (cached tokens
apart from the input, reasoning apart from the output). A step's or chat turn's count includes
what its [subagents](../agents/subagents.md) used, a stopped subagent's too; the step inspector
and each subagent's line in the transcript show what each one used and cost. A module step that
reports what it used of a paid service, such as OpenRouter's *Model call*, counts toward its run
the same way.

Claude reports what a turn cost before its reply ends, and Bruk doesn't wait for more once the
reply is in. What Claude reports spending after a chat's reply, from its own work once the reply
is over (a background command finishing, say), still counts toward that reply when it comes
before the reply's session closes. A step counts what its agent reported by its answer.

When an agent reports tokens but no cost (Codex, Antigravity), Bruk works the cost out from its
price list, the list prices per million tokens of the Codex and Gemini models, and marks it an
estimate; so does a module step that reports tokens without a cost. A step on a model the list
doesn't have says so in its transcript ("Codex reported no cost for this step and Bruk has no price
for …, so the run's cost leaves it out"): its tokens count, and the run's total and budget leave
its cost out. A chat turn on such a model says so in the chat the same way ("Codex reported no cost
for this reply and Bruk has no price for …, so the chat's cost leaves it out"): its tokens count,
and the chat's cost, and the Dashboard's, leave its cost out.

## Per-run budget

Each project has a per-run budget (Project Settings › Agents & limits › **Per-run budget limit**,
$5.00 unless changed). Once an agent step, or a module step that reports a cost, brings a run's
cost to it, the run waits at a budget gate ("Budget reached ($6.12 of $5.00)", in the Inbox and on
the step) when the run's Budget Guard has **Pause the run if the budget is reached** ticked. A run
starts with it ticked when Project Settings' "Pause run when per-run budget reaches 100%" is on, as
it is unless changed, and unticking or ticking it changes only that run. Approving lets it carry on
without asking again, and anything else (Stop Run included) stops it. With waiting off, the run
goes on and its Budget Guard shows it over the budget.

Estimates count toward the budget the same as billed costs. A total that includes one is shown
with a `~` on the gate and in the Budget Guard, which adds "~ Includes costs worked out from list
prices rather than billed."

The budget is checked when a step ends, not while it runs, so one long step can go past it by
whatever that step spends. The step timeout (Project Settings › Agents & limits) stops only a step
that goes quiet, not one that keeps working or runs a long command (for up to twice the timeout),
though an agent that only waits for subagents that have gone quiet counts as quiet, however often it
waits and whatever it writes between waits, so a subagent that hangs doesn't keep its step paying
for a model call every wait. Usage reports don't count as activity either. A step a run is held at
(Timed out, Needs sign-in, or Frozen because it moved its checkout; see
[Held runs](../workflows/held-runs.md)) counts what it used, and the budget is checked before
**Retry Step** runs it again: a run that has reached its budget waits at the budget gate first, and
runs the step again only once you approve.

## The Dashboard

Every token and cent a chat uses is recorded per turn and counted on the **Dashboard** next to
workflow runs, even after the chat is deleted, together with whether the cost was worked out
from list prices rather than billed. Such estimates (Claude's costs on any sign-in but an
Anthropic Console account or an API key, such as a subscription's usage at API rates or Claude
through Amazon Bedrock or Google Vertex AI, and Bruk's price list for Codex and Antigravity) are
shown with a `~` in the chat's header, the run's Budget Guard and the Dashboard, whose
**Estimated cost** counts them and whose "billed" figure leaves them out.

The Dashboard's cards are **Issues resolved**, **Pull requests merged**, **Runs**, **Tokens used**,
**Estimated cost** (at API rates, with what was billed under it) and **Agent working time**; below
them come tokens per day, by project and by provider, the projects worked on, the runs and chats
that used the most tokens, how long agents waited on you, and suggestions under **Worth a look**.

The Dashboard shows one week (Monday to Sunday) or one month at a time by the local calendar,
back to the first recorded run or chat: a run counts in the period it started in, and a chat turn
in the one it was recorded in. **Issues resolved** counts each issue once however many of its
runs succeeded, and leaves out runs that weren't for an issue. Filtered to one project, the billed cost, working
time and providers are that project's own.
