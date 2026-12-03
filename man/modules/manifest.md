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
| `Capability::process_with_login_shell_path()` | also read the login shell's `PATH` | finding the user's Node.js (Codex) or `gh` (GitHub Issues) when Bruk starts from Finder |
| `Capability::Storage` | use `data`, `cache` and scratch folders under `<Bruk home>/modules/<id>/` | installed agent versions, a private `CODEX_HOME` or `GEMINI_HOME` |
| `Capability::network([hosts])` | fetch from and download from those hosts: host names (no scheme), matched exactly, ignoring case, on every request and redirect | the ACP Registry, the hosts each agent downloads from (`github.com`, `nodejs.org`, the npm registry, `dl.google.com`), GitHub's and OpenRouter's APIs |
| `Capability::Settings` | load and save its own settings | what people chose on an agent's settings page or a settings pane |
| `Capability::AgentEnvironment` | read a session's variables and secrets | rarely needed; see [Host services](host-services.md) |
| `Capability::Notifications` | post macOS notifications and Inbox › Setup items | OpenRouter's "OpenRouter needs an API key" |
| `Capability::Secrets` | keep secrets of its own in the Keychain, and read the ones people pick for it from Bruk's | the API key Claude signs in with, the token or key people pick for GitHub Issues or OpenRouter |
| `Capability::WorkspaceRead` | read what Bruk's window shows: the selected project, the open run, its steps, their output and its changes (since 0.3) | views that show a run; see [Reading what the window shows](views.md#reading-what-the-window-shows) |

Ask for as little as you can. Preferences › Modules shows people what each module asks for, under
*Asks for*.
