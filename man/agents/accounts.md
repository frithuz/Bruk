# Personal and Work accounts

Use one workflow with different logins for different issues. An account belongs to one
provider in this Bruk profile. Its name helps you recognise it. Renaming it leaves its
login, assignments, runs and chats in place.

**After upgrading**, the account you already had for each provider is still there and is
its default. Check the login on its page in **Settings › Providers**. If an intake that
used to run by itself now waits, see [Repair automatic starts](#repair-automatic-starts).

## Set up two accounts per provider

1. In **Settings › Providers**, open Claude. If it isn't listed, choose **Add Account**,
   pick Claude and install it. Choose **Rename**, enter `Work` and **Save**. Sign in with
   your work subscription or API key. Check the identity shown on the account page.
2. Choose **Add Another Account**, enter `Personal`, choose **Add** and sign in separately.
   Use **Make Default** on Personal if you want projects without a preference to use it.
3. Do the same for Codex, using separate ChatGPT logins or OpenAI API keys. You now have
   two accounts named Work, one for each provider. Names must be unique within a provider.
4. In **Project Settings › Providers › Available accounts**, turn on **Limit Claude to
   approved accounts**. The list starts empty. Check Work and Personal and set **Claude
   account** to Work. Repeat for Codex. A new account needs approval before this project
   can use it. In a project for work alone, check only Work for each provider.

Without a limit, any account for that provider can be used. Choosing **Inherit** follows
the next default, even if it changes later. Choosing Work explicitly keeps Work. A missing
or unapproved choice needs attention even if another login is ready.

## Route two intakes to one workflow

Suppose your project has a workflow called **Triage** with one required `issue` input.
Claude summarises the issue and Codex checks the proposed changes. Both steps can stay
as written. Account choices live in Bruk, outside the workflow file.

1. Open **Project Settings › Issues & intake**. Leave **Start matching work automatically**
   off while trying the example. Connect an issue source under **Sources**.
2. Choose **Add Intake**, name it **Personal issues** and choose that source and **Issues**.
   Add a label filter for `personal`. Choose **Triage** and pick Personal for both providers.
   Choose **Preview**. Check the example issues and the automatic start message for each
   account. **Eligible** counts issues this intake would take, even if a login needs work.
   **Save** the intake.
3. Add **Work issues** underneath it with the same source, kind and workflow. Leave the
   filters empty and both accounts on **Inherit**. Preview should show the remaining
   eligible issues. Check that Claude and Codex both show Work from the project. Save.
4. **Sync** the [Work Queue](../projects/issues.md#finding-work-in-the-queue-and-run).
   Select a personal issue. Choose **Start Now** and, in **Review accounts**, switch just
   Codex to Work. **Run Once** uses Claude Personal and Codex Work for this run.
   **Cancel** leaves the item waiting. The next personal issue still uses both Personal
   accounts.

To start directly, open **Workflows › Triage › Run…** and pick an issue. Here both
accounts start at Work, the project choice, even for a personal issue. Pick Personal
for either or both and choose **Start**. The next form opens with the defaults again.

Bruk checks each provider separately. A one-time choice comes first, then the matching
intake for queued work, then the project, then the provider default. Every step using
that provider, including its subagents, shares that account. A **conditional** provider
may never be used. A workflow without agent steps has no account choices.

Waiting work picks up changes to these settings at start. A blocked item stays with
its first matching intake. Other eligible items can run, even through the same workflow.
Once started, a run keeps its accounts through pauses, retries and restarts of Bruk.

## Repair automatic starts

Automatic starts need an approved account that Bruk has confirmed is signed in for **every**
provider the workflow can use, including conditional paths. Bruk-managed,
linked and shared logins all count. A queued item that waits names every account that needs
attention.

| Provider | Separate Bruk-managed logins | Linked or shared login |
| --- | --- | --- |
| [Claude](anthropic-claude.md#signing-in) | Claude subscription, Anthropic API key | Shared Console, Amazon Bedrock or Google Vertex AI login |
| [Codex](openai-codex.md#signing-in) | ChatGPT browser or device sign-in, OpenAI API key | Link to your Codex CLI login |
| [Antigravity](google-antigravity.md#signing-in) | None | Shared CLI login |

You can link the CLI to only one Codex account. Only one Claude account at a time can
use a shared sign-in. Antigravity and providers without support for separate logins
have one account. Renaming a linked account to Work leaves it linked.

Open each account the item names in **Settings › Providers**, sign in if it needs it and
choose **Check Again**. Approve it for the project, or choose another account in the intake
or the default that intake inherits. When automatic starts are on and a slot opens, Bruk can
take the item. You can also use **Start Now** to run it manually once.

If an account shows **Sign-in unknown**, automatic starts wait because Bruk can't tell whether
it works. Antigravity shows this after each launch until a turn succeeds. Send it a chat
message, then choose **Check Again**.

A linked or shared login can change outside Bruk. For Codex and Claude's browser logins, Bruk
stops work when the agent reports a different identity than before. It can't tell for Amazon
Bedrock, Google Vertex AI or Antigravity. Use a separate login if you need the account to
stay independent of your other apps.

If the message names an [environment variable](../projects/environment.md) such as
`ANTHROPIC_API_KEY`, check **Project Settings › Environment** for a variable or secret
that could replace the selected login. Remove it from the agent's environment and sign
in on the account page instead. If the message names a repository settings file, check
that file for a login override. Changing the account name won't fix either conflict.

## Continue a run or chat

For **Needs sign-in**, open the original account in **Settings › Providers**, sign back
in with the same identity and choose **Check Again**. Check project approval too. Return
to the [held run](../workflows/held-runs.md) and choose **Resume** or **Retry Step**.
To change future steps, use an offered replacement such as **Use Claude · Work…**,
review the change and confirm **Change Account** before resuming. The replacement opens
fresh sessions. A step waiting on a conversation with that provider starts over without
the previous replies. Earlier attempts keep their history. Open **Run history**, select
the run and compare **Configured** with **Used**. Select a step to see which account ran it.

In a new [chat](../chats/README.md), pick **Provider**, then **Account** before sending
the first message. An existing chat keeps its account. Sign back in to that account to
continue, or start a new chat for a different account.

## Disconnect or remove an account

To disconnect a linked Codex login, choose **Sign Out** on that account's page.
Your Codex CLI stays signed in. Check the warning for a shared login, where signing
out can affect other apps.

To remove an account, select it in **Settings › Providers**, choose **Remove...** and
review the affected work before confirming **Remove**. Repair any defaults, approvals
and intakes that used it. Creating another account with the same name won't reconnect
earlier runs or chats.

These accounts identify the agent session. [Issue source connections](../projects/issues.md),
[Git and GitHub credentials](../projects/environment.md#git-and-github-in-shell-steps) and
[publishing credentials](../workflows/publishing-artifacts.md) stay separate. Check each
before allowing a workflow to post, push or publish.
