# Agent settings

An agent's settings page is a `SettingsSchema` that Bruk draws with its own controls, so a module
never depends on Bruk's UI. A schema has sections, and a section has:

- `Field`s, typed by `FieldKind`: `Bool`, `Choice`, `Text`, `Integer`, `Number`, `StringList`,
  `Path`, `Json` and `SecretPicker` (see
  [Picking one of Bruk's secrets](../settings-panes.md#picking-one-of-bruks-secrets)). A field can have a default,
  be required, and be shown only when a
  `FieldCondition` on other fields holds. A `Choice`'s options can carry a `description`, shown
  beside the label (what the option costs, say), and a `group` to be listed under; with
  `allow_custom` people can also type a value the list doesn't have.
- `InfoRow`s: read-only values, such as the Node.js version and path the Codex module found.
- `Notice`s: callouts, such as the caveats on Antigravity's settings page.
- `SettingAction`s: buttons, such as Codex's *Re-detect*. Pressing one calls
  `invoke_setting_action` with its id and the values on the page; return
  `SettingActionOutcome::RefreshSchema` or `RefreshStatus` to have Bruk ask again.

```rust
fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
    let node = self.detect_node(ctx)?;
    Ok(SettingsSchema::new()
        .with_section(
            SettingsSection::new("defaults", "Defaults").with_item(
                Field::new("model", "Model", FieldKind::Choice {
                    options: self.known_models(),
                    allow_custom: true,
                })
                .with_default("gpt-6.2-sol")
                .with_session_option_key("model"),
            ),
        )
        .with_section(
            SettingsSection::new("node", "Node.js")
                .with_item(InfoRow::new("node", "Found", node.describe()).with_monospace(true))
                .with_item(SettingAction::new("redetect", "Re-detect")),
        ))
}
```

Bruk draws the agent's page in Settings › Providers. Its header has the descriptor's name and
description, whether the agent is ready, and *Check Again*. Above the schema's sections it draws,
from what `status` and the descriptor say, the installed version with *Update to* the
`available_update` when there is one and *Check for Updates* otherwise, and, as the capabilities
allow, *Keep This Version* (`pin_version`, which *Let It Update* undoes) and *Go Back to* the
version before (`rollback_version`, after asking); before the first install, the
`DownloadPreview` (what, from where, how big, under which license) and a *Download and Install*
button that calls `install_or_update` with its progress and a Cancel; after a failed install, the
error, the version that still works and, when it's `retryable`, *Try Again*; the sign-in state
with each `AuthMethod` (a browser login's page, which Bruk opens unless the agent already did, a
device code to copy, a masked box for an API key), the time left and Cancel; Sign Out when
`supports_sign_out` is set, saying what it does to a `linked_login` or a `shared_machine_wide`
one (and, while the status is `Unknown`, to an agent whose capabilities say `machine_wide_login`); the status's `warnings` at the top and the descriptor's `caveats` at the bottom, under
*Good to know*. Switches and choices save when changed, typed values when people press Return or
Save, each checked against its field first; a `destructive` action asks before it runs. None of
it needs UI code in the module: a new agent module gets its page from its schema alone.

Bruk stores the values through the module's `SettingsStore` (ask for `Capability::Settings`), so
the module reads them with `ctx.settings().load(..)`. A field with a `session_option_key`
(`model`, `reasoning_effort`, `mode`, ...) is the default that a workflow step or a chat can
override for one session; Bruk puts the result in the `SessionStartRequest`. Make the
`reasoning_effort` field a choice: its options are the effort levels Bruk's pickers offer for the
agent, and a level a step, chat or older page asks for that isn't one of them moves to the nearest
one (`minimal` to `low`, say), or to the agent's default when Bruk can't place it, with a warning
in the session. `SettingsSchema::validate` checks a schema and `check_values` checks values
against it; call both in the module's tests.
