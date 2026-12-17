# Bruk and Bruk Dev

**Bruk** is the app you download. Stable releases and official prereleases use the same Bruk
folder and Keychain service. If you worked in an earlier local build, open Bruk to get back to
that work. Your data stays in place, including in a folder you chose outside `~/Bruk`.

**Bruk Dev** is the app built locally from source, even when optimized. You can keep both
apps in Applications. Look for the Dev icon and the profile in the window and menu bar.
Settings › Advanced shows the full folder. To update Dev, replace **Bruk Dev.app** with a new
local build. Only Bruk checks for official updates.

## Choosing what to keep

Opening Dev normally starts a fresh session, even when you open it from another copy of Dev.
It ignores `BRUK_HOME` and the Bruk folder you chose in setup. It never imports that folder.
Under `~/Library/Application Support/Bruk Dev/` you can find both kinds of data.

- **Sessions** holds a new folder for each ordinary launch. Dev can reclaim empty sessions at
  quit or on a later launch. A project, chat, run or pending attachment can leave files here.
  Save any work you need before quitting. The next launch starts fresh even if files remain.
- **Profiles** holds the profiles you name. Start Dev with `--dev-profile "UI Testing"` to
  create one. Use that same name to return to its projects, chats, settings and history after
  quitting or replacing the app. Use letters, numbers, spaces, dots, underscores or hyphens,
  up to 120 bytes. Begin with a letter, number or underscore and end without a space or dot.
  Supply a name only. There is no folder picker in Dev.

## Secrets and sign-in

Named Dev profiles use a separate Keychain service with separate entries for each database.
A fresh session keeps the built-in store in memory and forgets it on quit. Changes you make
in an [external vault](../projects/secrets.md#connect-a-store) can outlast any session.
Agent accounts have their own rules.

- [Claude](../agents/anthropic-claude.md) needs a separate login for each private home.
- [Codex](../agents/openai-codex.md) can link a named profile to your Codex CLI login file.
  Signing out of a linked login removes the link. You can also sign in separately.
- [Antigravity](../agents/google-antigravity.md) can use your existing CLI login in a named
  profile. **Sign Out** asks for confirmation because it affects other apps and profiles too.
  To disconnect just this profile, remove the provider instead.

Removing a provider or resetting a profile leaves shared accounts signed in. A provider can
still expire or revoke a login wherever you use it. Your conversations and settings stay
in their own profile.

## If the folder will not open

Only one running copy can own a folder. Quit the copy using it, wait for shutdown to finish
and try again, or open a different Dev profile. After a crash, reopen the same profile to
recover. If an earlier worker is still running, wait for it to finish. Leave `.bruk-lock`
and `.bruk-profile` in place. Removing them can let two apps write to the same data.

For a folder that belongs to the other app, open the original app. For a linked or nonempty
folder Dev cannot identify, pick a new name. Never point an older build at a folder in use.
Older builds may ignore both protections.

[Reset Bruk](../projects/resetting.md) affects only the open profile. Dev reopens that profile
after reset. Removing an app bundle leaves its data in place. Before removing a profile, reset
it to clear its own Keychain entries, quit Dev and save any remaining clones and worktrees.
Remove only that profile's folder once you have checked its contents.
