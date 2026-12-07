//! The settings pane in Settings › Modules › It's a Plan (`settings.pane`): the server, the API
//! key and the completed window for every project, and *Test Connection*.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ModuleSettingsHandler,
    services::LogLevel,
    settings::{
        Field, FieldKind, FieldProblem, InfoRow, SettingAction, SettingActionOutcome, SettingsMap,
        SettingsSchema, SettingsSection,
    },
};
use serde_json::json;

use crate::{
    DEFAULT_COMPLETED_DAYS, LOG_TARGET, MAX_COMPLETED_DAYS,
    api::{self, Client, Pause},
    check,
    config::{self, Server},
    settings,
};

/// What the last *Test Connection* found, and for which server and key.
#[derive(Debug, Clone)]
struct Checked {
    server: String,
    reference: String,
    account: String,
}

/// The module's settings pane.
pub struct ItsAPlanSettings {
    pause: Arc<Pause>,
    checked: Mutex<Option<Checked>>,
}

impl ItsAPlanSettings {
    pub fn new() -> Self {
        Self::with_pause(Arc::new(api::wait_out))
    }

    pub(crate) fn with_pause(pause: Arc<Pause>) -> Self {
        Self {
            pause,
            checked: Mutex::new(None),
        }
    }

    fn checked(&self) -> MutexGuard<'_, Option<Checked>> {
        self.checked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who the key acts as, from the last *Test Connection*, while the pane still has the server
    /// and key it checked.
    fn account_for(&self, saved: &SettingsMap) -> Option<String> {
        let server =
            config::text(saved, settings::SERVER).and_then(|raw| Server::parse(raw).ok())?;
        let reference = config::text(saved, settings::API_KEY)?;
        self.checked()
            .as_ref()
            .filter(|checked| checked.server == server.base() && checked.reference == reference)
            .map(|checked| checked.account.clone())
    }
}

impl Default for ItsAPlanSettings {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleSettingsHandler for ItsAPlanSettings {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let saved = config::pane_values(ctx).unwrap_or_default();
        Ok(pane_schema(self.account_for(&saved).as_deref()))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok(config::check_shared(values)
            .into_iter()
            .map(|(field, problem)| FieldProblem::new(field, problem))
            .collect())
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if action_id != settings::TEST_CONNECTION {
            return Err(ModuleError::unsupported(format!(
                "the setting action `{action_id}`"
            )));
        }
        let (server, reference) = match (
            config::text(values, settings::SERVER),
            config::text(values, settings::API_KEY),
        ) {
            (Some(server), Some(reference)) => (server, reference),
            (None, None) => {
                return Err(ModuleError::invalid_input(
                    "Set the server and pick an API key first.",
                ));
            }
            (None, Some(_)) => return Err(ModuleError::invalid_input("Set the server first.")),
            (Some(_), None) => return Err(ModuleError::invalid_input("Pick an API key first.")),
        };
        let server = Server::parse(server)
            .map_err(|problem| ModuleError::invalid_input(format!("The server {problem}.")))?;
        let key = config::read_picked(ctx, reference, "picked here", "Pick another.")?;
        let client = Client::new(ctx, &server, &key, self.pause.as_ref());
        match check::account(&client, &CancelToken::new()) {
            Ok(account) => {
                ctx.log().log(
                    LogLevel::Info,
                    LOG_TARGET,
                    &format!("itsaplan.connection.tested host={} ok=true", server.host()),
                );
                *self.checked() = Some(Checked {
                    server: server.base().to_owned(),
                    reference: reference.to_owned(),
                    account: account.describe(),
                });
                Ok(SettingActionOutcome::RefreshSchema)
            }
            Err(err) => {
                *self.checked() = None;
                if !err.is_cancelled() {
                    ctx.log().log(
                        LogLevel::Warn,
                        LOG_TARGET,
                        &format!(
                            "itsaplan.connection.tested host={} ok=false err={}",
                            server.host(),
                            err.describe()
                        ),
                    );
                }
                Err(err.into_module_error())
            }
        }
    }
}

/// The pane, with who the key acts as once *Test Connection* has found out.
fn pane_schema(account: Option<&str>) -> SettingsSchema {
    let mut connection = SettingsSection::new("connection", "Connection")
        .with_description(
            "Every project that takes its work from It's a Plan uses these, unless it sets its own under Project Settings › Issues & intake.",
        )
        .with_item(
            Field::new(
                settings::SERVER,
                "Server",
                FieldKind::Text {
                    placeholder: Some("https://plan.example.com".to_owned()),
                    multiline: false,
                },
            )
            .with_description("The address of your It's a Plan."),
        )
        .with_item(
            Field::new(
                settings::API_KEY,
                "API key",
                FieldKind::SecretPicker {
                    placeholder: Some("Choose your It's a Plan key".to_owned()),
                },
            )
            .with_description(API_KEY_HELP),
        )
        .with_item(
            SettingAction::new(settings::TEST_CONNECTION, "Test Connection")
                .with_description("Asks the server who the key acts as."),
        );
    if let Some(account) = account {
        connection = connection.with_item(InfoRow::new("account", "Acts as", account));
    }
    let issues = SettingsSection::new("issues", "Issues").with_item(
        Field::new(
            settings::COMPLETED_DAYS,
            "Show completed issues for",
            FieldKind::integer(Some(0), Some(i64::from(MAX_COMPLETED_DAYS))),
        )
        .with_description(format!(
            "How many days an issue completed in It's a Plan stays in the Work Queue, shown as done: 0 to {MAX_COMPLETED_DAYS}, where 0 shows none."
        ))
        .with_default(json!(DEFAULT_COMPLETED_DAYS)),
    );
    SettingsSchema::new()
        .with_section(connection)
        .with_section(issues)
}

/// What the key is and what it needs, on both levels' API key field.
pub(crate) const API_KEY_HELP: &str = "A personal key from It's a Plan's Account settings › API keys, added to Settings › Secrets. It acts with its owner's permissions, and needs to read and edit the project's work items and create labels.";
