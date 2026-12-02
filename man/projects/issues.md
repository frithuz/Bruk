# Issues and intake

A project can take its work from an issue tracker, synced into its Work Queue. Issue sources come
from modules: Project Settings › Issues & intake lists the sources of the modules that are on, each
with its module named on it (itsaplan is shown beside them but doesn't sync yet). The source a
project picks draws its settings page there, checks it and keeps it for that project.

The Work Queue's sync, **Test & Sync**, the `agent-working` label and the *Comment on issue* and
*Set issue status* workflow steps (whose `status:` moves the issue, as `closed`) go through the
project's source while its module is on, and the module can't be turned off in the middle of a sync.

## Intake filters

Intake filters and rules use the source's qualifiers. Bruk checks the standard ones (labels,
assignees, author, milestone, text, comments, dates and search expressions of those) on the issues
the source lists, and leaves the source's own (GitHub's `involves:`) to it.

## GitHub Issues

The built-in GitHub Issues module (`bruk.github`) makes a repository's open issues a project's work.
Its settings, per project under Project Settings › Issues & intake, are:

- **Repository**, filled in from the project's `origin`.
- **Sign-in**: your own `gh`, found on your login shell's `PATH` and run with its prompts off, or a
  personal access token picked from Bruk's secrets and sent to `api.github.com`, with no `gh`
  needed.

A sync lists the repository's open issues, oldest first, or searches them when the project has
intake filters (GitHub's search applies every one, `involves:` and the like included), up to 1000,
leaving out pull requests and other repositories' issues. An issue's author is trusted when GitHub
says they're the repository's owner, a member of its organization or a collaborator.

A project's GitHub repository and sign-in from before GitHub Issues was a module became the GitHub
module's settings for it on the first launch after the change. Pull requests keep using them, under
Project Settings › General › Pull requests, and only a GitHub Issues source adds "Closes #N" to
them.
