# Costs and budgets

## Tokens and cost

Each agent step's and chat turn's tokens and cost, and whether that cost is an estimate, come from
the agent's own usage reports, a failed turn's included, with each token counted once (cached tokens
apart from the input, reasoning apart from the output). A step's or chat turn's count includes
what its [subagents](../agents/subagents.md) used, a stopped subagent's too; the step inspector
and each subagent's line in the transcript show what each one used and cost. A module step that
reports what it used of a paid service, such as OpenRouter's *Model call*, counts toward its run
the same way.

When an agent reports tokens but no cost (Codex, Antigravity), Bruk works the cost out from its
price list, the list prices per million tokens of the Codex and Gemini models, and marks it an
estimate; so does a module step that reports tokens without a cost. A step on a model the list
doesn't have says so in its transcript, and its cost is left out of the run's total rather than
counted as zero.

## Per-run budget

Once an agent step, or a module step that reports a cost, brings a run's cost to the project's
per-run budget, the run waits at a budget gate ("Budget reached ($6.12 of $5.00)", in the Inbox and
on the step) when Project Settings' "Pause run when per-run budget reaches 100%" is on, or the run's
Budget Guard checkbox says so for that run. Approving lets it carry on without asking again, and
anything else (Stop Run included) stops it. With waiting off, the run goes on and its Budget Guard
shows it over the budget.

The budget is checked when a step ends, not while it runs, so one long step can go past it by
whatever that step spends. The step timeout (Project Settings › Agents & limits) stops only a step
that goes quiet, not one that keeps working. A step that timed out counts what it used, and the
budget is checked once **Retry Step** has run it to its end.

## The Dashboard

Every token and cent a chat uses is recorded per turn and counted on the **Dashboard** next to
workflow runs, even after the chat is deleted, together with whether the cost was worked out
from list prices rather than billed. Such estimates (a Claude subscription's usage at API rates,
Claude through Amazon Bedrock or Google Vertex AI, or Bruk's price list for Codex and Antigravity) are shown with a `~` in the chat's header, the
run's Budget Guard and the Dashboard, whose "billed" figure leaves them out.

The Dashboard shows one week (Monday to Sunday) or one month at a time by the local calendar,
back to the first recorded run or chat: a run counts in the period it started in, and a chat turn
in the one it was recorded in. **Issues resolved** counts each issue once however many of its
runs succeeded, and leaves out ad-hoc runs. Filtered to one project, the billed cost, working
time and providers are that project's own.
