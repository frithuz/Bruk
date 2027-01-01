# Resetting Bruk

Both resets in Settings › Advanced affect only the open profile. [Bruk Dev](../about/bruk-dev.md)
reopens the same profile after a full reset. Resetting Dev leaves other profiles, Bruk's folder
choice and any staged Bruk update in place. Shared provider logins stay signed in.

- **Reset Settings to Defaults** restores Bruk's settings, takes every agent off the list, and
  deletes the secrets only the settings referred to, with those modules keep for their agents.
  Projects, chats, runs, project secrets and installed agents stay. This restores the
  [30-day log retention period](../workflows/README.md#a-runs-view) and the
  [90-day artifact retention period](../workflows/README.md#keeping-local-artifacts)
  without deleting files immediately. It doesn't ask first.
- **Reset Bruk…** deletes everything Bruk alone controls and starts over at first-launch setup, as
  on a new install. It asks first, saying what goes, what stays and where. It can't be undone.

## What Reset Bruk deletes

- Bruk's database, including projects, chats, run history, settings, secret names,
  local [audit evidence](../workflows/audit-evidence.md) and pending deliveries.
  Export any records you need before confirming the reset.
- Keychain items Bruk made for that database, including its audit signing key,
  personal audit receiver credentials, app and project secrets, and items its
  modules keep.
- The profile's [local modules](../modules/managing.md), their approvals, settings, data and
  caches. Reset leaves disabled modules off throughout cleanup. The original folder or ZIP you
  selected outside the Bruk folder stays where it was.
- Installed agents, Bruk's Node.js and pnpm, and the agents' private homes with their logins.
  Bruk asks active providers and built-in modules to sign out Bruk-only accounts first.
- Everything in `runs/` and `chats/` that isn't a worktree, such as step bundles and attachments.
- Saved tool output and edits, including partial results, run previews, final diffs and review snapshots.
- The open profile's local workflow artifacts, including versions set to keep forever.
  Bruk shows how many [archive deliveries](../workflows/publishing-artifacts.md#check-one-version)
  are queued or in progress before deleting the queue. Reset cannot recall copies
  already delivered.
- In the official app, the saved folder choice and downloaded updates.
- Bruk's icon on the Bruk folder. An icon you gave the folder yourself stays.

## What stays

- Your repositories: those you linked, and those Bruk cloned, in `projects/` or the folder you
  chose for them, with what they hold (`.agents/bruk/` included).
- The git worktrees of runs and chats, where they are, with their branches and uncommitted
  changes. If you add the project again, the worktrees its runs left follow the usual cleanup of old
  run folders, after the days set in Settings › Advanced › **Log retention**. A worktree you no
  longer need goes with `git worktree remove`, as any other.
- Items in external vaults, including those you created through Bruk. Reset removes the
  [local references](secrets.md#remove-a-secret-or-delete-a-vault-item).
- Logins other apps use too: Antigravity's, Claude Code's, your own Codex login that Bruk links to,
  and those of `gh`, AWS, Google Cloud and SSH.
- Keychain items of any other Bruk folder on the Mac.
- Copies of workflow files you saved, files delivered elsewhere and observations already
  retained by an external OpenTelemetry backend.
- Separately saved evidence files and any audit settings and receiver
  credentials your administrator installed. See
  [Retire a profile](../workflows/audit-delivery.md#retire-a-profile).
- Any other file in the Bruk folder.

## How it goes

Runs, chats, installs and agents still going are stopped first, as when Bruk quits. Bruk then shows
that it's being reset, and first-launch setup once it's done. Choosing the same folder there gives a
new, empty database beside the repositories and worktrees that stayed.

The reset stops, and Settings › Advanced says why, when:

- **The Keychain is locked, or you refuse Bruk access to it.** The database stays, since it alone
  knows which Keychain items are Bruk's. Unlock the Keychain and reset again.
- **An agent can't be signed out**, because it doesn't start, say. Nothing is deleted. Try again, or
  choose **Reset Without Signing Out**: that login then stays on the Mac, and comes back if you set
  up the same Bruk folder again.
- **Some files can't be deleted.** Bruk lists them and keeps its database. Reset again, once they
  can be, to finish.

In Demo Mode **Reset Bruk…** is turned off: your own data is still open behind the sample data.
Turn off Demo Mode in the Bruk menu first. **Reset Settings to Defaults** works in both.

When you launch the official app with `BRUK_HOME` set, a reset reopens that folder with an empty
database. The folder remembered from first-launch setup is kept then: it's the one Bruk opens
without `BRUK_HOME`.
