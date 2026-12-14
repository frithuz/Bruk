# How Bruk loads a module

For a local package, Bruk reads [`module.json`](manifest.md) without running the program.
It checks the package layout, ID, protocol and module API compatibility. Before each launch,
including a restart, Bruk checks that this profile has [approved the request](managing.md)
and that the module is on. Each running copy of Bruk starts one process per active local
module, with the package folder as its working directory. Save persistent files in
[module storage](host-services.md) so replacing the package leaves them intact.

## From discovery to registration

Built-in modules use the Rust API directly. For a standalone Rust program the SDK calls
the same methods during the [protocol handshake](protocol.md#before-registration).

1. **Declare.** Keep `Module::manifest` cheap and return the same manifest every time. Bruk
   checks it with `ModuleManifest::validate` and checks the API with
   `ApiVersion::check_supports`. For a local package, the `module.hello` reply must match
   the reviewed manifest, protocol and features. A mismatch stops startup before the
   module can call host services.
2. **Initialize.** Bruk calls `Module::init` once per activation. For a local module this
   happens during `module.init`. The `ModuleContext` includes the module ID, host services
   and `HostInfo` with Bruk's version, module API, OS and architecture. The context is
   cheap to clone. Use the context supplied for each call to get the right scope.
3. **Register.** Return exactly the agents, definitions, issue sources and step types
   declared in `contributions` from `Module::agent_providers`, `Module::definitions`,
   `Module::issue_sources` and `Module::step_handlers`. Provide a `settings_handler`,
   `command_handler` or `view_provider` exactly when declaring a settings pane, commands
   or views respectively. Menu, toolbar and status bar items live in the manifest.
   Agent and issue source IDs must be unique across active modules. Bruk publishes all
   contributions together. If initialization or registration fails, Settings › Modules
   shows the reason and none of that module's contributions appear.

Calls can arrive concurrently on worker threads. Rust methods are synchronous. Check the
`CancelToken` during long calls. If a local module loses its connection, discard all session
and process handles. A fresh connection starts with a new handshake.

## Shutdown and restart

Bruk refuses to turn off, replace or uninstall a module while it has active work.
On a normal shutdown Bruk closes sessions and requests `Module::shutdown`. Clean up
promptly. Bruk limits the wait and can terminate an unresponsive executable. It cancels
pending restarts when you turn the module off, replace it, uninstall it, reset Bruk or quit.

After an unexpected disconnect, Bruk withdraws the contributions and may
[restart the module](managing.md#when-a-local-module-stops-responding). Never replay a
request on reconnect. A lost reply can leave a write uncertain. See
[Verifying an interrupted operation](verification.md) for how a module can help recover it.
