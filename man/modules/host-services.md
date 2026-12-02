# Host services

A module reaches the machine only through the services on its context. It doesn't start processes
with `std::process::Command`, open network connections, read the Keychain, or open Bruk's
database. Bruk applies the same rules to everything that goes through the services: processes run
in their own process group and stop with Stop or when Bruk quits, downloads are verified before
they land, secrets are removed from log lines.

| Service | Methods |
|---|---|
| `ctx.process()` | `run`, `spawn_piped`, `login_shell_path` |
| `ctx.storage()` | `data_dir`, `cache_dir`, `create_temp_dir` |
| `ctx.http()` | `get`, `send`, `download_file` |
| `ctx.settings()` | `load`, `save` (per `SettingsScope::Global` or `SettingsScope::Project(id)`) |
| `ctx.environment()` | `project_plain_vars`, `agent_env` |
| `ctx.log()` | `log`, `error`, `warn`, `info`, `debug` |
| `ctx.notifications()` | `notify`, `clear` |
| `ctx.secrets()` | `get`, `set`, `delete`, `get_picked` |
| `ctx.workspace()` | `selected_project`, `active_run`, `selected_step`, `step_output`, `run_diff` (see [Reading what the window shows](views.md#reading-what-the-window-shows)) |
| `ctx.ui_refresh()` | `refresh_view` (see [Drawing it again](views.md#drawing-it-again)) |

**Processes.** Describe a process with `ProcessSpec` and choose its environment with
`ProcessEnvMode`. `Minimal` gives the child only `PATH`, `HOME`, `LANG` and `TMPDIR`, plus what
the spec sets; use it for installs and probes. `Session(token)` gives it the session's
environment: the project's variables, its "Agent and steps" secrets and `SSH_AUTH_SOCK`, with
Bruk's own credentials removed. The module passes the token along and never sees the values.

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
    .with_env("CODEX_HOME", codex_home.display().to_string());
let child = ctx.process().spawn_piped(agent, cancel)?;
```

`EnvironmentService::agent_env` reads the same variables, secrets included, and needs
`Capability::AgentEnvironment`. Only use it when a value has to be read by the module itself
rather than reach a child process.

**Secrets.** A secret the module has to keep itself, such as an API key the agent can only read
from its environment, goes through `ctx.secrets()` rather than a file in `data_dir`. Bruk keeps it
in the Keychain, apart from every other module's and every other Bruk folder's, under a name of
the module's choosing (lowercase letters, digits, `.`, `-` and `_`), and removes the value from
everything the module logs or reports once it has been kept or read. An agent that keeps its own
login, as Codex does with an API key, needs none of this.

```rust
// Claude: the key typed into the sign-in form, kept for starting the adapter with.
ctx.secrets().set("anthropic-api-key", "Claude API key", &key)?;
let spec = match ctx.secrets().get("anthropic-api-key")? {
    Some(key) => spec.with_env("ANTHROPIC_API_KEY", key.expose()),
    None => spec,
};
```

**Storage.** `data_dir` is kept until the module is removed; `cache_dir` may be cleared by Bruk at
any time. Both are created on first use.

**HTTP requests.** `get` fetches JSON or text; `send` (since 0.2) sends any method with a body,
for an API that's written to, such as an issue tracker's. Every host involved, redirects included,
has to be in the module's `Capability::Network` list, and an `Authorization` header doesn't
follow a redirect to another host. A 307 or 308 repeats the request where it points; any other
redirect turns it into a GET without the body. Any status comes back as a response, so check it.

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

**Notifications.** A notification with `with_inbox_setup(true)` stays in Inbox › Setup until the
module clears it by its `dedupe_key`. Give it an action to take people to the fix:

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
