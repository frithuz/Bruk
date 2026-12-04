//! The settings pane (`settings.pane`): the key, the default model, notes about spend, and
//! *Test Connection*.

use std::sync::{Mutex, MutexGuard, PoisonError};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ModuleSettingsHandler,
    services::SettingsScope,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, InfoRow, Link, Notice, NoticeTone,
        SettingAction, SettingActionOutcome, SettingsMap, SettingsSchema, SettingsSection,
    },
};
use serde_json::{Value, json};

use crate::{
    CREDITS_URL, DEFAULT_MODEL,
    api::{self, KeyInfo},
    check_model_id, key, notices, setting_text, settings,
};

/// What the last *Test Connection* found, and for which key.
#[derive(Debug, Clone)]
struct Checked {
    reference: String,
    info: KeyInfo,
}

/// The module's settings pane in Preferences › Modules.
#[derive(Debug, Default)]
pub struct OpenRouterSettings {
    checked: Mutex<Option<Checked>>,
}

impl OpenRouterSettings {
    pub fn new() -> Self {
        Self::default()
    }

    fn checked(&self) -> MutexGuard<'_, Option<Checked>> {
        self.checked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the last *Test Connection* found, while the key it checked is still `picked`.
    fn checked_for(&self, picked: Option<&str>) -> Option<KeyInfo> {
        self.checked()
            .as_ref()
            .filter(|checked| Some(checked.reference.as_str()) == picked)
            .map(|checked| checked.info.clone())
    }
}

impl ModuleSettingsHandler for OpenRouterSettings {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let saved = ctx
            .settings()
            .load(SettingsScope::Global)
            .unwrap_or_default();
        let checked = self.checked_for(setting_text(&saved, settings::API_KEY));
        Ok(pane_schema(checked.as_ref()))
    }

    fn validate_settings(
        &self,
        ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        let mut problems = Vec::new();
        if let Some(model) = values.get(settings::DEFAULT_MODEL).and_then(Value::as_str)
            && let Err(message) = check_model_id(model)
        {
            problems.push(FieldProblem::new(settings::DEFAULT_MODEL, message));
        }
        // Bruk saves what passes, right after: with a key picked, the Inbox › Setup item about
        // having none goes.
        if problems.is_empty() && setting_text(values, settings::API_KEY).is_some() {
            notices::key_picked(ctx);
        }
        Ok(problems)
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
        let Some(reference) = setting_text(values, settings::API_KEY) else {
            return Err(ModuleError::invalid_input(
                "Pick your OpenRouter key first.",
            ));
        };
        let key = key::read_picked(ctx, reference).map_err(key::KeyError::into_module_error)?;
        match api::key_info(ctx, &key, &CancelToken::new()) {
            Ok(info) => {
                *self.checked() = Some(Checked {
                    reference: reference.to_owned(),
                    info,
                });
                notices::key_accepted(ctx, reference);
                Ok(SettingActionOutcome::RefreshSchema)
            }
            Err(err) => {
                *self.checked() = None;
                Err(err.into_module_error())
            }
        }
    }
}

/// The pane, with what *Test Connection* found about the picked key when it has checked it.
fn pane_schema(checked: Option<&KeyInfo>) -> SettingsSchema {
    let mut account = SettingsSection::new("account", "Account")
        .with_description("OpenRouter bills each model call to the account its key belongs to.")
        .with_item(
            Field::new(
                settings::API_KEY,
                "API key",
                FieldKind::SecretPicker {
                    placeholder: Some("Choose your OpenRouter key".to_owned()),
                },
            )
            .with_description(
                "Model call steps use this key unless a step picks its own. Add your key to Preferences › Secrets first; OpenRouter makes them under Settings › Keys.",
            ),
        )
        .with_item(
            SettingAction::new(settings::TEST_CONNECTION, "Test Connection")
                .with_description(
                    "Asks OpenRouter about the key: its name, what it has used, and what it may still spend.",
                )
                .with_visible_when(FieldCondition::is_set(settings::API_KEY)),
        );
    if let Some(info) = checked {
        for row in key_rows(info) {
            account = account.with_item(row);
        }
    }

    let models = SettingsSection::new("models", "Model calls").with_item(
        Field::new(
            settings::DEFAULT_MODEL,
            "Default model",
            FieldKind::Text {
                placeholder: Some(DEFAULT_MODEL.to_owned()),
                multiline: false,
            },
        )
        .with_description(
            "The model a step uses unless it names one, as OpenRouter names it (`<provider>/<model>`, listed at openrouter.ai/models). openrouter/auto lets OpenRouter pick one for each prompt.",
        )
        .with_default(json!(DEFAULT_MODEL))
        .with_required(true),
    );

    let spend = SettingsSection::new("spend", "Spend")
        .with_item(
            Notice::new(
                "spend_counted",
                NoticeTone::Info,
                "Each call's cost counts toward its run",
                "A run adds what each model call cost, as OpenRouter reports it, to its total, and waits at the project's per-run budget as it does after an agent step. The key's own limit on OpenRouter still applies.",
            )
            .with_link(Link::new("Credits on OpenRouter", CREDITS_URL)),
        )
        .with_item(
            Field::new(
                settings::SPEND_NOTES,
                "Notes",
                FieldKind::Text {
                    placeholder: Some("Who pays, the monthly cap, which key is for what".to_owned()),
                    multiline: true,
                },
            )
            .with_description("For whoever sets up Bruk; the module doesn't read them."),
        );

    SettingsSchema::new()
        .with_section(account)
        .with_section(models)
        .with_section(spend)
}

/// What *Test Connection* found about a key, as rows under it.
fn key_rows(info: &KeyInfo) -> Vec<InfoRow> {
    let mut rows = vec![InfoRow::new(
        "key_name",
        "Key",
        info.label
            .as_deref()
            .unwrap_or("Accepted (it has no name on OpenRouter)"),
    )];
    if let Some(used) = info.usage {
        rows.push(InfoRow::new("key_used", "Used", dollars(used)));
    }
    rows.push(match (info.limit, info.limit_remaining) {
        (Some(limit), Some(left)) => {
            let row = InfoRow::new(
                "key_limit",
                "Limit",
                format!("{} · {} left", dollars(limit), dollars(left.max(0.0))),
            );
            if left <= 0.0 {
                row.with_tone(NoticeTone::Warning)
            } else {
                row
            }
        }
        (Some(limit), None) => InfoRow::new("key_limit", "Limit", dollars(limit)),
        (None, _) => InfoRow::new(
            "key_limit",
            "Limit",
            "None: the key may spend all of the account's credits",
        ),
    });
    if info.is_free_tier {
        rows.push(
            InfoRow::new(
                "key_tier",
                "Account",
                "Free tier: no credits bought yet, and paid models need them",
            )
            .with_tone(NoticeTone::Warning),
        );
    }
    rows
}

/// An amount in US dollars, to the cent, or to a hundredth of a cent below one.
pub(crate) fn dollars(amount: f64) -> String {
    if amount != 0.0 && amount.abs() < 0.01 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}
