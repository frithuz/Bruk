//! The agent's settings page.
//!
//! The defaults a step or chat can override, which Bruk sets with `session/set_config_option`
//! after every open: the model, the reasoning effort and fast mode. The model and effort fields
//! offer what the agent's last check read from a session ([`SessionChoices`]): Codex refreshes
//! its catalog from OpenAI, so the lists here, the visible models of Codex 0.172's bundled catalog,
//! only stand in until then (BRUK-138). Also what shell commands don't see.

use factory_acp::choices::SessionChoices;
use factory_module_api::settings::{
    Field, FieldKind, SelectChoice, SettingsSchema, SettingsSection,
};

pub(crate) const EXCLUDE: &str = "shell_environment_policy.exclude";

/// The models Codex offers until a check reads them from a session. Others can be typed in.
const MODELS: &[&str] = &[
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.1-terra",
    "gpt-6.1-sol",
    "gpt-6-astra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.5",
];

/// The reasoning effort levels Codex offers until a check reads them from a session. Not every
/// model offers every level.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra"];

/// The model sessions use unless a step, chat or the page says otherwise, when Codex offers it.
const DEFAULT_MODEL: &str = "gpt-6.2-sol";

/// The effort sessions use unless a step, chat or the page says otherwise, when Codex offers it.
const DEFAULT_EFFORT: &str = "low";

fn choices(values: &[&str]) -> Vec<SelectChoice> {
    values
        .iter()
        .map(|id| SelectChoice::new(*id, *id))
        .collect()
}

/// The models Codex offers: as its last check read them from a session, or the fixed list.
pub(crate) fn models(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.models_or(|| choices(MODELS))
}

/// The reasoning effort levels Codex offers: as its last check read them from a session, or the
/// fixed list.
pub(crate) fn efforts(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.efforts_or(|| choices(EFFORTS))
}

/// `field` with `default` when `choices` has it: one Codex doesn't offer isn't the page's default.
fn default_if_offered(field: Field, choices: &[SelectChoice], default: &str) -> Field {
    if choices.iter().any(|choice| choice.value == default) {
        field.with_default(default)
    } else {
        field
    }
}

/// The page, its model and effort fields offering what `offered` has, each with its default when
/// Codex offers it.
pub(crate) fn schema(offered: &SessionChoices) -> SettingsSchema {
    let models = models(offered);
    let efforts = efforts(offered);
    let model = Field::new(
        "model",
        "Model",
        FieldKind::Choice {
            options: models.clone(),
            allow_custom: true,
        },
    )
    .with_session_option_key("model");
    let effort = Field::new(
        "reasoning_effort",
        "Reasoning effort",
        FieldKind::choice(efforts.clone()),
    )
    .with_session_option_key("reasoning_effort");
    let defaults = SettingsSection::new("session", "Session defaults")
        .with_item(default_if_offered(model, &models, DEFAULT_MODEL))
        .with_item(default_if_offered(effort, &efforts, DEFAULT_EFFORT))
        .with_item(
            Field::new("fast-mode", "Fast mode", FieldKind::choice([
                SelectChoice::new("on", "On"),
                SelectChoice::new("off", "Off"),
            ]))
            .with_default("off")
            .with_session_option_key("fast-mode"),
        )
        .with_item(
            Field::new(EXCLUDE, "Hide from shell commands", FieldKind::StringList)
                .with_description("One environment variable name or pattern per line. Bruk also hides CODEX_CONFIG.")
                .with_session_option_key(EXCLUDE),
        );
    SettingsSchema::new().with_section(defaults)
}
