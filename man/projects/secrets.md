# Secrets and credentials

Settings › Secrets keeps the secrets Bruk uses for you. Their values live in your Keychain, or in
the secret manager you read them from, and never in `bruk.db` or a repository. `bruk.db` keeps
only what Bruk needs to list them: each secret's name, its kind, its last four characters and its
expiry date.

[Bruk Dev](../about/bruk-dev.md) uses a separate Keychain service for named profiles.
A fresh Dev session keeps Bruk's own secrets in memory and forgets them on quit.
Provider logins follow the [agent's sign-in rules](../agents/README.md).

A secret is one of two things:

- **An environment secret**: an environment variable for the agent and the workflow shell steps.
  It is either an app secret, shared with every project or with none, or a project's own secret
  under Project Settings › Environment. MCP servers' `${NAME}`s are filled from these too.
- **A credential**: a value Bruk reads for you, by name, and never hands to an agent or a shell
  step. You can use a credential to sign a project in to GitHub, or pick it on a module's settings.

## Credentials

The **Credentials** card in Settings › Secrets lists every credential. **Add Credential** asks for:

- **Kind**: **GitHub token**, **API key** or **Other**.
- **Name**: what pickers and lists call it, e.g. *Work GitHub* or *It's a Plan*.
- **Value**: the token or key itself. The field is masked.
- **Expires**: an optional [expiry date](#expiry-dates).

The kind shows as the row's badge. It also names the Keychain item, e.g. *Bruk: API key — It's a
Plan*. Credentials stay sealed: no agent, chat or shell step gets one in its environment.

What each kind is for:

- **GitHub tokens** are what a project can sign in to GitHub with. Pick one for worktree
  cleanup under Project Settings › General › Pull requests, or for the
  [GitHub](issues.md#github) source. A GitHub token's row lists the projects that
  sign in with it. **Use a Token Instead...** on a project's Sign-in row saves the token you paste
  as a GitHub token named after the project, e.g. *web GitHub token*.
- **API keys** and **Other** credentials are for modules. A module's secret picker lists the app
  secrets under *App secrets*, then every credential under its kind: *GitHub tokens*, *API keys*,
  *Other credentials*. A project's GitHub sign-in lists GitHub tokens only.

GitHub tokens saved before credentials had kinds became GitHub token credentials, still picked
wherever they were. If Bruk can't verify who selected the token for a module, open that
[module’s settings](../modules/managing.md#settings) and choose the token again. A token
used for worktree cleanup needs a separate selection for the GitHub issue source.
The Keychain items take the new names the next time Bruk starts and can
reach the Keychain.

## GitHub in chats

Under **Project Settings › General › Pull requests**, check the repository and choose a
**Sign-in**. When you prune chat worktrees, Bruk uses that sign-in to ask GitHub whether a
branch's pull request merged. Choosing a token here doesn't give it to the agent.

To [open a pull request](../chats/worktrees.md#opening-a-pull-request) yourself, commit your
changes and use **Changes › Terminal** to run `git push -u origin HEAD`. Then open the pull
request on GitHub or run `gh pr create`. An agent can do this for you only if `gh` is
signed in for the agent and its sandbox allows network access.

## GitHub CLI in shell steps

The GitHub credentials you select for worktree cleanup and issue sources stay separate from workflow
shell commands. To [open a pull request](../workflows/README.md#open-a-pull-request) with
`gh`, sign in with `gh auth login` beforehand or add `GH_TOKEN` as an environment secret
under **Project Settings › Environment** with **Agent and steps** access. That access also
shares the secret with the project's agents. Shell steps never inherit Bruk's own `GH_TOKEN`.

## Expiry dates

When you add or update a secret or a credential, you can give it the date it expires: press **No
expiry date** and pick the day from the calendar. **×** beside the date clears it. Secrets saved
before dates existed have none. The date has no time of day: the secret counts as expired from the
start of that day, in your local time.

A row with a date shows it:

- **Expires Mar 3, 2027**, more than 14 days away.
- **Expires in 5 days · Mar 3, 2027**, with a warning, once it is 14 days away or less.
- **Expired · Mar 3, 2027**, in red, from that day on.

The same notices (*Expires in 5 days*, *Expired*) show beside the name in module secret pickers,
in the project's list of saved GitHub tokens and on its Sign-in row. The date is only a reminder:
Bruk keeps using the value until you update it, and the service decides when the value stops
working. The date is kept in Bruk's database alone, never in the Keychain or a repository.

## Updating a value

Every secret and credential has **Update…** wherever it's listed: Settings › Secrets, a project's
Environment and its Inherited from App Secrets list, and the project's Sign-in row under Project
Settings › General › Pull requests. The field opens empty: Bruk never shows or fills in the current
value.

- A Keychain secret takes a new value, in a masked field.
- A secret read from a secret manager takes a new reference, e.g. a new `secret/app/linear` path
  in HashiCorp Vault.
- The expiry date shows as it is. Pick another day, clear it with **×**, or keep it. To change only
  the date, leave the value empty.

The secret keeps its name, so everything that uses it gets the new value the next time it reads
it. That covers projects that sign in with a GitHub token, module settings that picked it, and
`${NAME}` lookups. Every preview, the project's Sign-in row included, shows the new last four
characters at once. Runs and chats that start afterwards get the new value, and an open chat reads
it again before its next turn. Setup problems in the Inbox about that secret clear.

An app secret is shared: updating it from a project's Inherited from App Secrets list changes it for
every project it's shared with. To give one project a different value, use **Override** there.

## Redaction

Bruk hides the entire contents of known secret fields, even for a one-character value.
In ordinary text it masks values of eight or more characters wherever they appear.
For shorter values it checks the characters on either side. Letters, numbers and
underscores count as part of a word. For instance, Bruk masks `dev` in `token=dev`,
but leaves `development` intact. A short secret embedded in another word can remain
visible. Avoid printing secrets in commands, logs and messages.
