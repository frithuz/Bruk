# The manifest and capabilities

`ModuleManifest::new` takes the module's id, name and version, and records the API version the crate
was built against (`API_VERSION`). Ids are 1 to 64 lowercase letters, digits, `.`, `-` and `_`,
starting with a letter or a digit; built-in modules use `bruk.<name>`. The id names the module's
folder (`<Bruk home>/modules/<id>/`), its settings, and its log category (`bruk::module::<id>`).

Capabilities say which host services the module may use. Bruk refuses every call the manifest
doesn't cover, for built-in modules too, so a missing capability shows up the first time the code
runs, in tests as well.

| Capability | Lets the module | For example |
|---|---|---|
| `Capability::process()` | run processes, and spawn them with pipes | the agent itself, `--version` probes |
| `Capability::process_with_login_shell_path()` | also read the login shell's `PATH` | finding the user's Node.js (Codex) or `gh` (GitHub) when Bruk starts from Finder |
| `Capability::Storage` | use `data`, `cache` and scratch folders under `<Bruk home>/modules/<id>/` | installed agent versions, a private `CODEX_HOME` or `GEMINI_HOME` |
| `Capability::network([hosts])` | fetch from and download from those hosts: host names (no scheme), matched exactly, ignoring case, on every request and redirect | the ACP Registry, the hosts each agent downloads from (`github.com`, `nodejs.org`, the npm registry, `dl.google.com`), GitHub's and OpenRouter's APIs |
| `Capability::Settings` | load and save its own settings | what people chose on an agent's settings page or a settings pane |
| `Capability::AgentEnvironment` | read a session's variables and secrets | rarely needed; see [Host services](host-services.md) |
| `Capability::Notifications` | post macOS notifications and Inbox › Setup items | OpenRouter's "OpenRouter needs an API key" |
| `Capability::Secrets` | keep secrets of its own in this profile's secret store, and read the ones people pick for it from Bruk's | the API key Claude signs in with, the token or key people pick for GitHub or OpenRouter |
| `Capability::WorkspaceRead` | read what Bruk's window shows: the selected project, the open run, its steps, their output and its changes (since 0.3) | views that show a run; see [Reading what the window shows](views.md#reading-what-the-window-shows) |

Ask for as little as you can. Settings › Modules shows people what each module asks for, under
*Requested access*.

## Native package layout

Give the package folder the same name as the module ID. The
[Notes example](../../protocol/1.0/examples/acme.notes/module.json) has a static
`module.json` at the root and an executable `bin/notes` that uses Python 3.
It adds one field in Settings. The [package schema](../../protocol/1.0/package.schema.json)
adds an `entrypoint` to the declaration returned by
[`module.hello`](protocol.md#before-registration). Keep both declarations in sync.

Use a relative path with forward slashes. Include supporting files in the folder.
Avoid links, parent paths and aliases. Give the executable permission to run.
The name `external` and Bruk's built-in module IDs are reserved.

Bruk reads packages from `<Bruk home>/modules/external/<module-id>/`. Inspection
doesn't start the executable. A package that fails inspection has its own error
and leaves other packages available. Keep writable files in the module's
[storage](host-services.md) outside this folder so they survive replacement.

For a ZIP, place `module.json` and its files at the archive root or inside one
top-level folder. Use a ZIP tool that preserves Unix executable permissions.
Include only regular files and directories. Bruk checks a staged copy before
switching versions. It never runs an installer script.

An update with the same ID can inherit trust even when it came from another
author. Bruk doesn't verify publisher identity. Asking for more access, including
another network host or the login shell's PATH, requires a new review. Removing
a package removes its approval. Saved settings and data remain in the profile.
