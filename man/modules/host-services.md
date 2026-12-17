# Host services

Use the services on your module context for processes, network access, storage and credentials.
Bruk checks each request against your approved [capabilities](manifest.md). It can stop managed
process groups on cancellation, timeout or quit, verify downloads and redact known secrets
from logs. Never log credentials or read Bruk's database directly.

These checks cover calls to Bruk. Your executable runs with your user's operating system
privileges. Direct access to files or the network bypasses Bruk's services. Bruk also decides
[agent tool permissions](agent-providers/sessions.md) separately from a module's grants.

| Service | Methods |
|---|---|
| `ctx.process()` | `run`, `spawn_piped`, `spawn_piped_with_exit`, `login_shell_path` |
| `ctx.storage()` | `data_dir`, `cache_dir`, `create_temp_dir` |
| `ctx.http()` | `get`, `send`, `download_file` |
| `ctx.settings()` | `load`, `save` (per `SettingsScope::Global` or `SettingsScope::Project(id)`) |
| `ctx.environment()` | `project_plain_vars`, `agent_env` |
| `ctx.log()` | `log`, `error`, `warn`, `info`, `debug`, `agent_startup` |
| `ctx.notifications()` | `notify`, `clear` |
| `ctx.secrets()` | `get`, `set`, `delete`, `get_picked` |
| `ctx.workspace()` | `selected_project`, `active_run`, `selected_step`, `step_output`, `run_diff` (see [Reading what the window shows](views.md#reading-what-the-window-shows)) |
| `ctx.ui_refresh()` | `refresh_view` (see [Drawing it again](views.md#drawing-it-again)) |

**Processes.** Describe a process with `ProcessSpec` and choose its environment with
`ProcessEnvMode`. `Minimal` gives the child only `PATH`, `HOME`, `LANG` and `TMPDIR`, plus what
the spec sets; use it for installs and probes. `Session(token)` gives it the session's
environment: the project's variables, its "Agent and steps" secrets and `SSH_AUTH_SOCK`, with
Bruk's own credentials removed. You can pass the token without reading any values. It works
only for your module on the connection that received it. Ending the session invalidates the
token and stops its processes. Use `project_plain_vars` to read plain project variables.
Reading secrets with `agent_env` requires `AgentEnvironment`. Both calls exclude Bruk's internal
credentials and variables the project keeps out of child processes.

`with_required_env` sets a variable the process mustn't start without: when Bruk's rules would
remove or change it (Bruk's own credentials, secrets the project excludes, or `HOME`, which is
always the user's real home folder), the process doesn't start and `run` or `spawn_piped` fails
instead.

```rust
// Probing Node.js for the Codex module: no project secrets needed.
let probe = ProcessSpec::new(&node)
    .with_arg("--version")
    .with_env_remove_prefix("npm_config_")
    .with_timeout_secs(10);
let output = ctx.process().run(probe, cancel)?;

// Starting the agent for a session: the session's environment, plus the module's own CODEX_HOME.
let agent = ProcessSpec::new(&codex_acp)
    .with_current_dir(&request.working_dir)
    .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
    .with_required_env("CODEX_HOME", codex_home.display().to_string());
let child = ctx.process().spawn_piped(agent, cancel)?;
```

`EnvironmentService::agent_env` reads the same variables, secrets included, and needs
`Capability::AgentEnvironment`. Only use it when a value has to be read by the module itself
rather than reach a child process.

**Secrets.** The module's private store is independent of the default
destination in Settings › Secrets. [Secret providers](secret-providers.md)
cannot use `get_picked`, including through a retained context.

A secret the module has to keep itself, such as an API key the agent can only read
from its environment, goes through `ctx.secrets()`. Bruk and named Bruk Dev profiles use separate
Keychain services. Each database has its own namespace within its service. Fresh Bruk Dev
sessions and isolated tests keep these secrets in memory. Each module chooses a name
(1 to 64 lowercase letters, digits, `.`, `-` and `_`). Bruk removes the value
from everything the module logs or reports once it has been kept or read. It needs
`Capability::Secrets`, as does `get_picked`, which reads one of Bruk's own secrets that people
picked on the module's settings pane (see
[Picking one of Bruk's secrets](settings-panes.md#picking-one-of-bruks-secrets)). An agent that
keeps its own login, as Codex does with an API key, needs none of this. An agent provider deletes
what it keeps for its agent in `forget_secrets`, which Bruk calls when people remove the agent or
reset Settings (see [Removing the agent](agent-providers/signing-in.md#removing-the-agent)).

```rust
// Claude: the key typed into the sign-in form, kept for starting the adapter with.
ctx.secrets().set("anthropic-api-key", "Claude API key", &key)?;
let spec = match ctx.secrets().get("anthropic-api-key")? {
    Some(key) => spec.with_env("ANTHROPIC_API_KEY", key.expose()),
    None => spec,
};
```

**Storage.** Bruk creates `data_dir` and `cache_dir` on first use. Uninstalling a package leaves
the module's data in the profile. Bruk may clear the cache at any time. `create_temp_dir`
makes a new, empty folder in the module's own scratch area with the prefix you supplied.

**HTTP requests.** `get` fetches JSON or text; `send` (since 0.2) sends any method with a body,
for an API that's written to, such as an issue tracker's. URLs are `https://` only. Every host
involved, redirects included, has to be in the module's `Capability::Network` list, and
`Authorization` and `Cookie` headers don't follow a redirect to another host. A 307 or 308
repeats the request where it points; any other redirect turns it into a GET without the body, and
a request fails after 10 redirects. Unless the request sets its own (`with_timeout_secs`,
`with_max_bytes`), it fails after 120 s or past 8 MiB of response, and any request, downloads
included, fails when it can't connect within 15 s or its response doesn't start within 30 s. Any
status comes back as a response, so check it.

```rust
// The GitHub module, signed in with a token picked from Bruk's secrets.
let request = HttpRequest::post(format!("https://api.github.com/repos/{repo}/issues/{n}/comments"))
    .with_header("Authorization", format!("Bearer {}", token.expose()))
    .with_json(&json!({ "body": body }));
let response = ctx.http().send(request, cancel)?;
```

**Downloads.** `download_file` writes to a `.part` file next to the destination, checks the size
and the checksum (`Checksum::Sha256Hex` or npm's `Checksum::Sri`), and only then renames it into
place, so a failed download leaves nothing behind. The destination has to be inside the module's
data or cache folder. Progress goes to the `ProgressSink` the install was given.

```rust
let destination = ctx.storage().data_dir()?.join(&version).join("codex-acp.tgz");
let download = DownloadRequest::new(tarball_url, destination)
    .with_checksum(Checksum::Sri(integrity))
    .with_max_bytes(200 * 1024 * 1024);
ctx.http().download_file(download, progress, cancel)?;
```

**Notifications.** A notification with `with_inbox_setup(true)` shows in Inbox › Setup, with your
module's badge, its title, body and tone, and its action as a button, until the module clears it by
its `dedupe_key` or is turned off, or people dismiss it. Posting again with the same key updates
the item rather than adding another, and an item people dismissed comes back when the module posts
it again. Give it an action to take people to the fix: the settings page of one of the module's own
agents, or an `https://` URL. Bruk refuses any other, and a notification without a key or title:

```rust
ctx.notifications().notify(
    Notification::new("node-missing", "Codex needs Node.js", "Install Node.js 22 or later.")
        .with_tone(NoticeTone::Warning)
        .with_inbox_setup(true)
        .with_action(NotificationAction::new(
            "Open Codex settings",
            ActionTarget::OpenAgentSettings { provider: AgentProviderId::from_static("codex") },
        )),
)?;
// ... and once Node.js is found:
ctx.notifications().clear("node-missing")?;
```

Each notification also shows as a macOS notification, unless it's posted with
`with_system_notification(false)`, its title starting with your module's name ("Codex: Codex needs
Node.js") so it can't be taken for one of Bruk's own, once per key: posting the same key again, as each step that
fails for the same reason might, updates its item without notifying again, until the module clears
the key, people dismiss its item or the module is turned off. While people have snoozed the
Inbox's notifications, none shows, then or later. Pressing one opens the Inbox on its item. Say what
to fix where people already look as well, such as in the error a step or settings pane action
returns.

**Logging.** Bruk records module messages in the `modules` category with the module ID
and the supplied `target` in brackets. For requests and commands, the host records the
host or executable name, outcome and elapsed time. Keep credentials, full URLs, arguments,
payloads and raw errors out of your messages. Bruk removes known secrets but cannot
recognize every credential. Use `ModuleError::kind()` for a safe failure category.

For an agent process, hold the guard returned by `ctx.log().agent_startup()` from launch
through the initial handshake. Bruk's ACP client does this for you. To observe exits
between turns, use `spawn_piped_with_exit`. Its callback receives the process ID and
an optional exit status on a background thread. Hosts without exit reporting use
`spawn_piped` and skip the callback. See [Reading Bruk's system logs](../troubleshooting/logging.md).
