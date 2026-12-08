# Projects and the Bruk folder

Everything Bruk stores lives in one folder, `~/Bruk` by default:

```text
~/Bruk/
├── bruk.db           SQLite: projects, preferences, project settings, secrets' names (not their values), run history, chats and their token use
├── projects/<name>/  Repositories Bruk cloned for you
├── runs/<run-id>/    Per-run step bundles and isolated git worktrees
├── chats/<chat-id>/  Per-chat attachments and the chat's worktree
└── modules/<id>/     Each module's data, cache and scratch folders (installed agents, Bruk's Node.js and pnpm, their private homes)
```

On first launch Bruk asks where to create this folder. Picking anything other than `~/Bruk`
is remembered in `~/Library/Application Support/Bruk/location` (one line, the folder's path).
Choosing a folder that already contains `bruk.db` reuses it as-is.

Projects come in two kinds:

- **Cloned** — Bruk runs `git clone` into the default projects directory, which is
  `projects/<name>` in the Bruk folder unless changed in Settings › General (accepts any git
  URL, scp-style address, local path, or GitHub `owner/repo` shorthand).
- **External** — a clone you already have stays where it is; Bruk only records its path.

Removing a project (**Remove**, which doesn't ask first) never deletes its files, and for a clone
Bruk made, the status line says where it still is. Its run history, chats and project secrets go
with it.

Data from the old location (`~/Library/Application Support/software-factory/factory.db`) is
offered for a one-time import during setup; the original file is left untouched.

Set `BRUK_HOME` to use a specific folder and skip setup (handy for development).

- [Issues and intake](issues.md): taking a project's work from an issue tracker.
- [Secrets and credentials](secrets.md): environment secrets, credentials of every kind, expiry
  dates, and updating a value in place.
- [Definitions](definitions.md): the agents, skills, workflows and composites a project keeps in
  `.agents/bruk/`, and every key their files take.
