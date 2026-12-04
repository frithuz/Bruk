# Issues and intake

A project can take its work from an issue tracker, synced into its Work Queue. Issue sources come
from modules: Project Settings › Issues & intake lists the sources of the modules that are on, each
with its module named on it (itsaplan is shown beside them but doesn't sync yet). The source a
project picks draws its settings page there, checks it and keeps it for that project.

The Work Queue's sync, **Test & Sync**, the `agent-working` label and the *Comment on issue* and
*Set issue status* workflow steps (whose `status:` moves the issue, as `closed`) go through the
project's source while its module is on, and the module can't be turned off in the middle of a sync.

## Intake

Project Settings › Issues & intake also decides which of the source's open issues become work, and
which workflow each one runs:

- **Search filters** narrow what becomes work. An issue that doesn't pass them, or (with **Only
  queue issues from members and collaborators**, on unless turned off) whose author the source
  doesn't trust, waits in Unmatched, where you can still queue it yourself.
- **Intake rules**, in order: an issue runs the workflow of the first rule it matches, else the
  **Fallback workflow**. One that matches no rule, with no fallback, waits in Unmatched. With no
  rules and no fallback at all, every issue queues as Unassigned, for you to pick its workflow.
  Intake only sends an issue to a workflow an issue can run: one with an input of type issue,
  which gets the issue, and no other required input that lacks a default (see
  [Inputs](definitions.md#inputs)). A rule or fallback that names any other is flagged here and by
  Validate in the workflow editor, and the issues it sends wait in Ready for agents as **Can't
  take issues**, saying why. So do the issues of a workflow switched off in Project Settings ›
  Workflows, as **Off**, and of a held-back one (see
  [Held-back workflows](../workflows/held-runs.md#held-back-workflows)); Start Now is unavailable
  for them, and the issue's inspector says why.
- **Start matching work automatically** starts queued issues at each sync, until as many as **Runs
  at once for this project** says (1 to 16, 2 unless changed; also under Agents & limits) are in
  progress. Off, they wait in Ready for agents until you press **Start Now**, which starts one
  whatever that limit says, its workflow getting the issue.
- **Update the issue as work moves**: **Add the label agent-working while a run is active**, and
  **Link the pull request so merging closes the issue**, which adds "Closes #N" to the pull request
  a run opens (with a GitHub Issues source only).

Filters and rules use the source's qualifiers. Bruk checks the standard ones (labels, assignees,
author, milestone, mentions, missing fields, text, comments, dates and search expressions of those)
on the issues the source lists, and leaves the source's own (GitHub's `involves:`) to it.

## GitHub Issues

The built-in GitHub Issues module (`bruk.github`) makes a repository's open issues a project's work.
Its settings, per project under Project Settings › Issues & intake, are:

- **Repository**, filled in from the project's `origin`.
- **Sign in with**: **GitHub CLI (gh)**, your own `gh`, found on your login shell's `PATH` and run
  with its prompts off, or a **Personal access token** picked from the GitHub tokens in
  Preferences › Secrets and sent to `api.github.com`, with no `gh` needed. The token needs read and
  write access to the repository's issues.

A sync lists the repository's open issues, oldest first, or searches them when the project has
intake filters (GitHub's search applies every one, `involves:` and the like included), up to 1000,
leaving out pull requests and other repositories' issues. An issue's author is trusted when GitHub
says they're the repository's owner, a member of its organization or a collaborator.

A project's GitHub repository and sign-in from before GitHub Issues was a module became the GitHub
module's settings for it on the first launch after the change. Pull requests keep using them, under
Project Settings › General › Pull requests.
