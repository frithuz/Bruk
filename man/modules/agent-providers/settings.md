# Agent settings

The [account](README.md#account-lifecycle) selected in Settings › Providers determines
which settings, actions, secret selections and model choices Bruk loads. Keep using
the context passed to the action even if the user switches pages before it finishes.

An agent's settings page is a `SettingsSchema` that Bruk draws with its own controls, so a module
never depends on Bruk's UI. A schema has sections, and a section has:

- `Field`s, typed by `FieldKind`: `Bool`, `Choice`, `Text`, `Integer`, `Number`, `StringList`,
  `Path`, `Json` and `SecretPicker` (see
  [Picking one of Bruk's secrets](../settings-panes.md#picking-one-of-bruks-secrets)). A field can have a default,
  be required, and be shown only when a
  `FieldCondition` on other fields holds. A `Choice`'s options can carry a `description`, shown
  beside the label (what the option costs, say), and a `group` to be listed under; with
  `allow_custom` people can also type a value the list doesn't have. A pop-up of eight options
  or more starts with a filter box: typing narrows it to the options with the text in their
  label, value, description or group.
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
version before (`rollback_version`, after asking); with `supports_version_choice`, a box for a
version to install and keep, whether or not one is installed; before the first install, the
`DownloadPreview` (what, from where, how big, under which license) and a *Download and Install*
button that calls `install_or_update` with its progress and a Cancel; after a failed install, the
error, the version that still works and, when it's `retryable`, *Try Again*; the sign-in state
with each `AuthMethod` (a browser login's page, which Bruk opens unless the agent already did, a
device code to copy, a masked box for an API key), the time left and Cancel; Sign Out when
`supports_sign_out` is set, saying what it does to a `linked_login` or a `shared_machine_wide`
one (and, while the status is `Unknown`, to an agent whose capabilities say `machine_wide_login`); the status's `warnings` at the top and the descriptor's `caveats` at the bottom, under
*Good to know*. Switches and choices save when changed, typed values when people press Return or
Save, each checked against its field first; a `destructive` action asks before it runs. Saving
checks only the fields people changed and saves the others as they are, so a value saved earlier
that its field no longer offers, such as an effort level the agent's sessions stopped listing,
never stops the page saving. Under a choice that takes no typed-in values and sets a session
option, such a value gets a hint naming what sessions use instead: for the `reasoning_effort`
field the level a session moves it to ("`extra_high` isn't offered now; sessions use `xhigh`"),
for the others the agent's default. It stays saved until people pick another. None of it needs UI
code in the module: a new agent module gets its page from its schema alone.

Bruk stores the values through the module's `SettingsStore` (ask for `Capability::Settings`), so
the module reads them with `ctx.settings().load(..)`. A field with a `session_option_key`
(`model`, `reasoning_effort`, `mode`, ...) is the default that a workflow step or a chat can
override for one session; Bruk puts the result in the `SessionStartRequest`. Make the
`reasoning_effort` field a choice: a level a step, chat or older page asks for that isn't one of
its options moves to the nearest one (`minimal` to `low`, say), or to the agent's default when
Bruk can't place it, with a warning in the session. `SettingsSchema::validate` checks a schema and
`check_values` checks values against it; call both in the module's tests.

Bruk's pickers offer the models and effort levels `status` lists (`AgentStatus::available_models`
and `available_efforts`, written as the agent's sessions write them), and Bruk saves them with the
check. Without effort levels there, the pickers offer the `reasoning_effort` field's options.
Validate and a running step or chat check a subagent's model against the models the last check
listed. So list the same models and levels on the page, as the `model` and `reasoning_effort`
fields' options, and leave a field without a default its options don't have (`validate` refuses
one on a choice that takes no typed-in values). Bruk's own agent modules read both lists from a session their check opens once the agent is
signed in, `factory_acp::choices::SessionChoices::read` on the check's connection, which keeps
them in the module's data folder; `SessionChoices::kept` gives the page and later checks what the
last one read, so the lists the module ships with only stand in until then. The ACP client sends
each option's value as the session's option lists it, so `xhigh` reaches an agent that lists
`extra_high` as `extra_high`.
