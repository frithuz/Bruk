# Settings panes

A settings pane (`settings.pane`) gives a module a page for its own settings. For example,
OpenRouter lets people choose a key from Bruk's secrets, set a default model and test the
connection. A module can contribute a pane without adding an agent.

Bruk adds the module's name to the Settings sidebar under **Modules**, or under
**Telemetry** if the manifest also declares an [exporter](exporters.md). Local packages
appear after approval. Bruk reads the pane only when the module is on.

List the pane in the manifest with `with_settings_pane()`, and return a `ModuleSettingsHandler`
from `Module::settings_handler`. The handler is the contract of an agent's settings page:
`settings_schema` describes the page as a `SettingsSchema` (see
[Settings](agent-providers/settings.md)), and `invoke_setting_action` runs its buttons.
`validate_settings` is called before Bruk saves, with the pane's values (defaults filled in, each
already fitting its field), for checks the schema can't make by itself, such as two fields that
only make sense together; return a `FieldProblem` per field that's wrong. It runs on every change,
so keep it quick.

```rust
impl Module for WebhookModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.webhook"), "Webhook", "0.3.0")
            .with_description("Posts run results to a webhook.")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::network(["api.example.com"]))
            .with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(WebhookSettings))
    }
}

impl ModuleSettingsHandler for WebhookSettings {
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("endpoint", "Endpoint")
                .with_item(Field::new("enabled", "Post results", FieldKind::Bool).with_default(false))
                .with_item(
                    Field::new("token", "Token", FieldKind::secret_picker())
                        .with_required(true)
                        .with_visible_when(FieldCondition::equals("enabled", true)),
                )
                .with_item(SettingAction::new("test", "Test Connection")),
        ))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        // ... cross-field checks; an empty list lets Bruk save.
        Ok(Vec::new())
    }
}
```

Bruk draws the pane with the same controls as an agent's page, saves each change once it fits its
field and passes `validate_settings` (showing what doesn't under its field), and stores the values
through the module's `SettingsStore` under `SettingsScope::Global`, so the module reads them with
`ctx.settings().load(SettingsScope::Global)`. Ask for `Capability::Settings`. Bruk saves only the
pane's own fields and leaves anything else in the module's settings as it is. A module with both a
pane and agents shares one settings map between them, so keep their field ids apart. When an action
finishes, the pane says so ("Test Connection: done.") or shows its error; one that returns
`RefreshSchema` or `RefreshStatus` has Bruk ask for the pane again.

## Private sign-in actions

Use API 0.11 for a masked input attached to a module pane button. A module
can offer this action, its own browser or desktop flow, or both.

```rust
SettingsSection::new("account", "Work account")
    .with_item(SettingAction::new("token", "Sign in").with_private_input("Service token"))
    .with_item(SettingAction::new("browser", "Open browser"))
```

Bruk sends the value once, only when the user submits that action for the
current module and account. It clears the draft on cancellation, submission,
dismissal and changes of account or connection. Use
`ModuleSettingsHandler::invoke_private_action` for the token. The argument
after the resolved settings map is a separate `SecretString`. In the
[wire example](../../protocol/1.0/examples/private-action.ndjson), the action
declares only a `private_input` label of up to 256 bytes. The call to
`settings.invoke_private_action` receives `action_id`, `values` and `input`.
The input must be nonempty and at most 65,536 bytes. The return type is
`SettingActionOutcome`, as for an ordinary button.

Keep the input out of defaults, field validation, ordinary settings, labels,
diagnostics and telemetry. With the `secrets` grant you may keep a credential
in the module's [private OS store](host-services.md), under a name scoped to
the account. Use the ordinary `invoke_setting_action` handler for the browser
button. Start sign-in only on a user action. A [secret provider](secret-providers.md)
must return `SignInRequired` or `Locked` from background work and cannot use
the consumer picker.

## Picking one of Bruk's secrets

A `FieldKind::SecretPicker` field lets people pick one of the secrets Bruk keeps (Settings ›
Secrets: the app's "Agent and steps" secrets and its credentials of every kind) from a list of
their names, so an API key is never typed into, or shown on, the module's page. The list puts the
app's secrets under *App secrets*, then the credentials under their kind: *GitHub tokens*, *API
keys* and *Other credentials*. Beside a name, it says when a secret expires within 14 days or has
expired. The list ends with *Manage Secrets…* to open Settings › Secrets, and a field whose secret
was deleted says *Secret not found*. With eight secrets or more, the list starts with
a box that narrows it as people type a name. The field's value is the picked secret's
reference, an opaque string; read the secret it stands for when it's needed:

```rust
fn invoke_setting_action(
    &self,
    ctx: &ModuleContext,
    _action_id: &str,
    values: &SettingsMap,
) -> Result<SettingActionOutcome, ModuleError> {
    let reference = values.get("token").and_then(|value| value.as_str())
        .ok_or_else(|| ModuleError::invalid_input("pick a token first"))?;
    let token = ctx.secrets().get_picked(reference)?
        .ok_or_else(|| ModuleError::invalid_input("the token was deleted: pick another"))?;
    let request = HttpRequest::get("https://api.example.com/v1/status")
        .with_header("Authorization", format!("Bearer {}", token.expose()));
    ctx.http().get(request, &CancelToken::new())?.error_for_status()?;
    Ok(SettingActionOutcome::Ok)
}
```

`get_picked` requires `Capability::Secrets` and a selection in Bruk's picker for this module
and profile. A project selection works only in calls for that project. Use the context passed
to the current call. Saving a reference in module settings or a workflow cannot authorize a
read. A secret picker can't have a default.

Bruk reads the value from the bound store and redacts it from module
logs and reports. Read it when needed so rotating the credential takes effect. An authorized
lookup can return `None` if the value is missing. Deleting a credential revokes the selection.
If Bruk denies access, direct the user to review the field and pick again.
