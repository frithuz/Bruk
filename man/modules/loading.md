# How Bruk loads a module

1. Bruk calls `Module::manifest`, checks it with `ModuleManifest::validate`, and checks its API
   version against its own (`ApiVersion::check_supports`). A module that fails either isn't
   loaded. Keep `manifest` cheap, and return the same manifest every time.
2. It calls `Module::init` once, with a `ModuleContext`. The context carries the module's id,
   facts about the host (`HostInfo`: Bruk's version, the OS and architecture) and the host
   services. It is cheap to clone, so keep a copy if the module needs it later.
3. It asks for each contribution point the module contributes to: `Module::agent_providers`,
   `Module::settings_handler`, `Module::definitions`, `Module::issue_sources`,
   `Module::step_handlers`, `Module::command_handler` and `Module::view_provider`. What they
   return has to match the
   manifest's `contributions`: exactly the agent provider ids it lists, a settings handler exactly
   when it lists a settings pane (`with_settings_pane()`), exactly the definitions it lists
   (`with_definitions(...)`), exactly the issue sources and step types it lists
   (`with_issue_source(...)`, `with_step_type(...)`), a command handler exactly when it lists
   commands (`with_command(...)`), and a view provider exactly when it lists views
   (`with_view(...)`). Menu, toolbar and status bar items are data in the manifest alone.
4. When the module is turned off or Bruk quits, Bruk closes every session the module opened and
   calls `Module::shutdown`.

People can turn any module off in Preferences › Modules, where Bruk lists each module with its
version, description, the capabilities it asks for and what it contributes. A module that is off
is still checked as far as its manifest when Bruk starts, but isn't initialised, and contributes
nothing: its agents can't run (a run with a step ahead that asks for one stops before its next
step, and a chat with one is frozen, until the module is back on) and leave Preferences › Providers and a new chat's
agent picker, its settings pane isn't shown, its
definitions aren't in any project's catalog, its step types aren't in the palette, and its
commands, menu items, toolbar items and status bar items (and so its views) leave the window.
Turning it on runs steps 2 and 3; turning it off runs step 4, and Bruk refuses while one of
its agents has a session open or is opening one, installing or signing in, or one of its steps,
commands or views is running.
Its settings are kept either way, and Bruk remembers the choice in `bruk.db`.

Every call into a module also gets the `ModuleContext`, so most modules never store it.

Calls come from Bruk's worker threads, never from the UI thread, and can come from several threads
at once. Traits are synchronous: block in them as needed, and check the `CancelToken` a long call
is given.
