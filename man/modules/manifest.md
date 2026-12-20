# The manifest and capabilities

The [manifest](../../protocol/1.0/manifest.schema.json) identifies the module, lists its
[contributions](README.md#contribution-guides) and requests access to Bruk's services.
In Rust, `ModuleManifest::new` takes the ID, name and package version and records the
[API version](compatibility.md) the crate was built against (`API_VERSION`).

Choose a stable ID of 1 to 64 lowercase ASCII letters, digits, `.`, `-` and `_`, starting with
a letter or digit. Bruk reserves `external` and the IDs of its built-in modules. The ID names
your module's storage folder (`<Bruk home>/modules/<id>/`), settings and log category
(`bruk::module::<id>`).

## Requested access

Bruk checks [host service](host-services.md) requests against the module's declaration.
For a local package, the active profile's approval must also cover the request. An executable
runs with the user's operating system privileges and can access files or the network directly.
Bruk decides [agent tool requests](agent-providers/sessions.md#sandbox-modes) separately.

| JSON `kind` | Rust capability | What Bruk provides |
| --- | --- | --- |
| `process` | `Capability::process()` | Run commands and spawn children with pipes. To read the login shell's `PATH`, request `allow_login_shell_path: true` with `Capability::process_with_login_shell_path()`. |
| `storage` | `Capability::Storage` | Data, cache and scratch folders for this module. |
| `network` | `Capability::network(["api.example.com"])` | HTTP requests and downloads. Bruk matches host names exactly, ignoring case, on every request and redirect. |
| `settings` | `Capability::Settings` | Load and save the module's global and project settings. |
| `agent_environment` | `Capability::AgentEnvironment` | Read a live session's resolved environment, including secrets. Passing the session token to a process doesn't require this capability. |
| `notifications` | `Capability::Notifications` | Post macOS notifications and Inbox › Setup items. |
| `secrets` | `Capability::Secrets` | Store module credentials and read secrets the user selected for this module in the relevant scope. A reference alone grants no access. |
| `artifact_export` | `Capability::ArtifactExport` | Receive separately authorized [artifact deliveries](artifact-exporters.md). |
| `workspace_read` | `Capability::WorkspaceRead` | Read [what the window shows](views.md#reading-what-the-window-shows), including the selected project, open run, steps, output and changes. |

Declare [secret store operations](secret-providers.md) under
`contributions.secret_provider`. Bruk reviews them individually. A secret
provider may request `secrets` to store its own sign-in credentials. It
cannot read credentials through the consumer picker.

Request only what you use. For example, `{"kind":"network","hosts":["api.example.com"]}`
allows one host. **An empty or omitted `hosts` list allows any host.** Bruk rejects unknown
capabilities and unexpected fields in a capability request. Commands and UI placements
belong under `contributions`.

## Native package layout

Put `module.json` at the package root. The [package schema](../../protocol/1.0/package.schema.json)
adds an `entrypoint` to the declaration returned by [`module.hello`](protocol.md#before-registration).
Keep the protocol, feature lists and manifest in sync. Compare the
[Rust Greeting package](../../examples/native-module/greeting/module.json) and the
[JavaScript Notes package](../../protocol/1.0/examples/acme.notes/module.json).

Use a relative path such as `bin/greeting` with forward slashes. Give the file permission to
run. Include supporting files inside the package. Use only regular files and directories.
Avoid links and `.` or `..` path components. For a ZIP, put everything at the archive root
or inside one top-level folder and preserve Unix executable permissions.

Bruk stages and validates a copy without running the program. Limit the ZIP and the unpacked
package to 1 GiB each. Include at most 20,000 files and directories. Keep `module.json`
within 8 MiB. The [installed folder](managing.md#installing-a-local-module) must be
`<Bruk home>/modules/external/<module-id>/`. Keep writable data in the module's separate
storage so it survives replacement.

An update with the same ID can inherit trust even from a different author. Bruk doesn't
verify publisher identity. Access beyond the previous approval, including another host,
unrestricted network access or the login shell's `PATH`, requires a new review. Uninstalling
removes the package and approval. Saved settings and data remain in the profile.

See [Build a standalone module](standalone.md) for packaging and
[testing](testing.md) for conformance checks.
