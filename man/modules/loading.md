# How Bruk loads a module

1. Bruk calls `Module::manifest`, checks it with `ModuleManifest::validate`, and checks its API
   version against its own (`ApiVersion::check_supports`). A module that fails either, or whose id
   another module already uses, isn't loaded. Keep `manifest` cheap, and return the same manifest
   every time.
2. It calls `Module::init` once, with a `ModuleContext`. The context carries the module's id,
   facts about the host (`HostInfo`: Bruk's version, the module API version it offers, the OS and
   architecture) and the host services. It is cheap to clone, so keep a copy if the module needs it
   later.
3. It asks for each contribution point the module contributes to: `Module::agent_providers`,
   `Module::settings_handler`, `Module::definitions`, `Module::issue_sources`,
   `Module::step_handlers`, `Module::command_handler` and `Module::view_provider`. What they
   return has to match the manifest's `contributions`: exactly the agent provider ids it lists, a
   settings handler exactly when it lists a settings pane (`with_settings_pane()`), exactly the
   definitions it lists (`with_definitions(...)`), exactly the issue sources and step types it
   lists (`with_issue_source(...)`, `with_step_type(...)`), a command handler exactly when it
   lists commands (`with_command(...)`), and a view provider exactly when it lists views
   (`with_view(...)`). No other module may already provide one of its agents or issue sources.
   Menu, toolbar and status bar items are data in the manifest alone. When `init` fails, or what
   the module returns doesn't match (Bruk then calls `Module::shutdown`), the module isn't loaded,
   and Preferences › Modules lists it under *Didn't load* with the reason.
4. When Bruk quits, it closes every session still open and then calls `Module::shutdown`. Turning
   the module off calls it too, once nothing of the module's is running (see below), and clears the
   module's Inbox › Setup items.

People can turn any module off in Preferences › Modules, where Bruk lists each module with its
version, description, the capabilities it asks for and what it contributes. A module that is off
is still checked as far as its manifest when Bruk starts, but isn't initialised, and contributes
nothing: its agents can't run (a new run of a workflow with a step that asks for one doesn't start,
a run already going stops before its next step until it's resumed, and a chat with one is frozen)
and leave Settings › Providers and a new chat's agent picker, its settings pane isn't shown, its
definitions aren't in any project's catalog, its issue sources aren't offered, its step types
aren't in the palette, and its commands, menu items, toolbar items, status bar items and views
leave the window. Turning it on runs steps 2 and 3, and leaves it off, saying why, when they fail;
turning it off runs step 4, and Bruk refuses while one of its agents has a session open or is
opening one, installing or signing in, or one of its steps, issue source calls (a sync, say),
commands, views or settings pane actions is running. Its settings are kept either way, and Bruk
remembers the choice in `bruk.db`.

Every call into a module also gets the `ModuleContext`, so most modules never store it.

Calls come from Bruk's worker threads, never from the UI thread, and can come from several threads
at once. Traits are synchronous: block in them as needed, and check the `CancelToken` a long call
is given. A panic in a call is caught and becomes an error ("the module panicked while …"), so one
module can't take Bruk down.
