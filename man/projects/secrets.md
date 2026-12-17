# Secrets and credentials

To save a secret for one project, open **Project Settings › Environment**, choose
**Add Variable** and turn on **Store as secret**. Enter a name such as `DEPLOY_TOKEN`,
paste the value into the masked field and choose **Save Variable**. On a new profile
Bruk saves it in macOS Keychain, the only built-in store.

A teammate can [link a vault field](#store-new-or-link-existing) under the same name.
Both of you can use `${DEPLOY_TOKEN}` in the same project without changing a tracked
file. Bruk keeps the name, store, item reference, labels and access settings in this
profile. It keeps the value out of its database and the repository.

## Who gets the value

- **Environment secrets** go to the project's agents and workflow shell steps. Those
  programs can read them. Bruk also fills in `${NAME}` in
  [MCP server settings](../agents/mcp-servers.md).
- **App Environment Secrets** in **Settings › Secrets** let you share a value. Choose
  **Add Secret**, enter the name and choose **All projects** or **No projects**.
  In a project's **Project Settings › Environment › Inherited from App Secrets**, use **Exclude** to
  leave one out, **Re-include** to restore it or **Override** to give that project
  a different value. A project secret of the same name wins.
- **Credentials** stay sealed. Bruk uses one for the sign-in or module you choose.
  It never adds credentials to an agent's or shell step's environment.

## Connect a store

1. Open **Settings › Modules** and [install a module](../modules/managing.md#installing-a-local-module)
   from a source you trust. Review **Requested access**, including which operations it
   offers, then choose **Approve All & Turn On**. A native module runs with your Mac
   account's privileges. The provider handles the actual values it reads or saves.
   Turning it on gives it no automatic access to secrets in other stores.
2. Open the module's settings and connect your account or vault. Depending on the
   module, start sign-in in a browser or desktop app, enter a token in a masked field
   and press the corresponding button, or use both. The private field goes to that
   action only. It isn't a saved setting. Modules can keep sign-in credentials in
   this profile's private Keychain storage, independent of your chosen vault.
   [Audit delivery credentials](../workflows/audit-delivery.md) also stay separate.
3. Open **Settings › Secrets › Secret Storage**. Use **Refresh Stores** to check which
   accounts are available and what each supports. If several stores can save new
   items, choose a **Default for new secrets**. Changing it leaves saved items and
   open forms on their original store.

[Bruk Dev](../about/bruk-dev.md#secrets-and-sign-in) separates named profiles. A fresh
Dev session uses memory for its built-in store and forgets those values on quit.
Writing to an external vault can still make a lasting change.

## Store new or link existing

Choose the store when you add an environment secret or a credential. When Keychain
is the only choice, just enter the masked value. When the store offers both actions,
choose how to get the value.

- **Store new** sends the value to the named provider in plain text. The field is
  masked on screen. Check the store before saving. Once the store confirms creation,
  Bruk lists the item as **Managed**.
- **Link existing** leaves the vault unchanged. Enter an **Exact reference** in the
  format the module expects, or use **Search** if offered. Choose **Find**, select
  the precise item or field, then save. A store with read-only access can offer
  linking alone. Bruk lists the selection as **Linked**.

An item such as *Deployment* in *Work* might hold both a username and a token.
A link points to the field you chose, even when several fields share one parent
item. Bruk shows labels such as *Work* and *Deployment token*. Keep sensitive data
out of names and labels. Enter values only in the masked field.

## Credentials

In **Settings › Secrets › Credentials**, choose **Add Credential**. Pick a kind,
give it a name such as *Work GitHub*, then [store the value or link a field](#store-new-or-link-existing).
You can also set an [expiry date](#expiry-dates). Choose **Save Credential**.

- **GitHub token** is available for worktree cleanup under **Project Settings ›
  General › Pull requests** and for the [GitHub issue source](issues.md#github).
  Select it separately in each place. **Use a Token Instead...** on a project's
  **Sign-in** row lets you save or link a token there. Its row in Settings › Secrets
  lists the projects that sign in with it.
- **API key** and **Other** are for modules. A module's secret picker offers app secrets
  and credentials grouped by kind, including GitHub tokens. Pick one only if you trust
  that module to read the value. A project's GitHub sign-in offers GitHub tokens only.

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

Choose **No expiry date** to pick a day from the calendar or press **×** to clear it.
The date is a local reminder. The service decides when the value stops working.
Bruk keeps using it even after the date passes.

Rows, pickers and GitHub sign-in show **Expires Mar 3, 2027** for a date more than
14 days away. Within 14 days a warning shows the time left, for example **Expires
in 5 days · Mar 3, 2027**. From the start of that day in your local time, the row
shows **Expired · Mar 3, 2027** in red.

## Updating a value

- For a **Managed** item, choose **Update…** and enter the replacement value if the
  store supports it. Review the projects and modules that use the secret. If other
  names in this profile point to the same item, Bruk warns you before replacement.
  Check the list even if you think the fields are different.
- For a **Linked** item, rotate the value in the vault. To point the name at a
  different field, choose **Change Link…**, find the field and save. Check who
  will receive the new value first.
- To change only the expiry date, leave the value or lookup empty and save.

The next chat turn or workflow step reads the current value. Changing an app secret
from **Inherited from App Secrets** affects every project that uses it. Choose
**Override** to change just one project's value.

## Remove a secret or delete a vault item

| Action | What happens |
| --- | --- |
| **Unlink** | Removes the local name for a linked field. The vault item stays as it was. |
| **Remove from Bruk** | Removes the local name for a managed external item, even if the store is offline. Other links keep working and stay linked. None gains permission to manage the item. |
| **Delete** or **Remove** for Keychain | Removes Bruk's own Keychain item for this profile. |
| **Update… › Delete Vault Item…** | Deletes a managed external item, including its other fields, if the provider supports deletion. Check the store and item in the separate confirmation before agreeing. |

Bruk blocks vault deletion while another known link or secret in this profile depends
on the same parent item, including a different field or another project's secret.
It can't check other profiles or apps. If you're unsure, remove only the local name.
[Resetting Bruk](resetting.md) also leaves external vault items alone.

## Repair a connection

If the store is locked, signed out, turned off or missing, Bruk stops affected work.
It won't switch stores or open a sign-in prompt in the background. Follow the action
in **Inbox** or use **Module Settings** beside the problem in **Settings › Secrets**.
Enable the module, reconnect the original account or unlock the store. Choose **Check
Again**. If a linked field is gone, use **Change Link…** to select its replacement.

## Check an unconfirmed write

A connection can drop after the vault saved or deleted an item. Inspect the store,
item and operation ID shown with the secret. When the original provider reconnects,
Bruk asks for the outcome if the provider supports **Check writes**. You can also
choose **Check Again**. Checking never repeats the write.

| Outcome | What to do |
| --- | --- |
| Confirmed success | Bruk applies the result once. Only confirmation of the original creation with its item and reference can recover a new **Managed** item. |
| Confirmed failure | Use **Retry…** and enter the value again. For a failed deletion choose **Update… › Retry Vault Deletion…** and confirm. |
| Pending | Wait for the vault to finish and check again later. |
| Unknown or no way to check | Inspect the vault before doing anything else. Use **Link Manually…** if available, or **Discard Operation** to stop checking. |

A manual link always stays **Linked**. Finding an item doesn't prove that Bruk
created it. Discarding an operation leaves the vault untouched and removes an
unconfirmed new secret from Bruk. It can't undo a write or prove that it failed.

## Redaction

Bruk hides the entire contents of known secret fields, even for a one-character value.
In ordinary text it masks values of eight or more characters wherever they appear.
For shorter values it checks the characters on either side. Letters, numbers and
underscores count as part of a word. For instance, Bruk masks `dev` in `token=dev`,
but leaves `development` intact. A short secret embedded in another word can remain
visible. Avoid printing secrets in commands, logs and messages.
