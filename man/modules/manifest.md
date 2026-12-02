# The manifest and capabilities

`ModuleManifest::new` takes the module's id, name and version, and records the API version the
crate was built against (`API_VERSION`). Ids are lowercase letters, digits, `.`, `-` and `_`;
built-in modules use `bruk.<name>`. The id names the module's folder
(`<Bruk home>/modules/<id>/`), its settings, and its log category (`bruk::module::<id>`).

Capabilities say which host services the module may use. Bruk refuses every call the manifest
doesn't cover, for built-in modules too, so a missing capability shows up the first time the code
runs, in tests as well.

| Capability | Lets the module | The agent modules use it for |
|---|---|---|
| `Capability::process()` | run processes, and spawn them with pipes | the agent itself, `--version` probes |
| `Capability::process_with_login_shell_path()` | also read the login shell's `PATH` | finding the user's Node.js when Bruk starts from Finder |
| `Capability::Storage` | use `data`, `cache` and scratch folders under `<Bruk home>/modules/<id>/` | installed agent versions, a private `CODEX_HOME` or `GEMINI_HOME` |
| `Capability::network([hosts])` | fetch from and download from those hosts | the ACP Registry, `nodejs.org`, the npm registry |
| `Capability::Settings` | load and save its own settings | what people chose on the agent's settings page |
| `Capability::AgentEnvironment` | read a session's variables and secrets | rarely needed; see [Host services](host-services.md) |
| `Capability::Notifications` | post macOS notifications and Inbox › Setup items | "Codex needs Node.js 22 or later" |
| `Capability::Secrets` | keep secrets of its own in the Keychain, and read the ones people pick for it from Bruk's | the API key Claude signs in with |
| `Capability::WorkspaceRead` | read what Bruk's window shows: the selected project, the open run, its steps, their output and its changes (since 0.3) | views that show a run; see [Reading what the window shows](views.md#reading-what-the-window-shows) |

Ask for as little as you can. Modules from outside Bruk will show this list to people before they
can be turned on.
