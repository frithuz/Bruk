//! The agent's settings page.
//!
//! The defaults a step or chat can override: the model, the effort, and Claude's `fast` and
//! `ultracode` switches. Bruk sets each with `session/set_config_option` after every
//! `session/new`, `session/load` and `session/resume`, when the adapter offers the option. The
//! mode isn't here: the step's or chat's sandbox mode decides it.

use factory_module_api::settings::{
    Field, FieldKind, InfoRow, SelectChoice, SettingsSchema, SettingsSection,
};

/// The models Claude's `model` option offers. Others can be typed in.
pub(crate) const MODELS: &[(&str, &str)] = &[
    ("default", "Default (Opus)"),
    ("opus", "Opus"),
    ("fable", "Fable"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

/// The values of Claude's `effort` option.
pub(crate) const EFFORTS: &[(&str, &str)] = &[
    ("default", "Default"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
];

pub(crate) fn models() -> Vec<SelectChoice> {
    choices(MODELS)
}

fn choices(values: &[(&str, &str)]) -> Vec<SelectChoice> {
    values
        .iter()
        .map(|(value, label)| SelectChoice::new(*value, *label))
        .collect()
}

/// The page: the session defaults, and where Bruk keeps Claude's own files.
pub(crate) fn schema(config_dir: Option<&str>) -> SettingsSchema {
    let defaults = SettingsSection::new("defaults", "Defaults")
        .with_description("Used unless a step or chat chooses otherwise.")
        .with_item(
            Field::new(
                "model",
                "Model",
                FieldKind::Choice {
                    options: models(),
                    allow_custom: true,
                },
            )
            .with_default("default")
            .with_session_option_key("model"),
        )
        .with_item(
            Field::new("effort", "Effort", FieldKind::choice(choices(EFFORTS)))
                .with_description("How much Claude thinks before it answers.")
                .with_default("default")
                .with_session_option_key("reasoning_effort"),
        )
        .with_item(
            Field::new("fast", "Fast mode", FieldKind::Bool)
                .with_description("Faster output, on models that offer it.")
                .with_default(false)
                .with_session_option_key("fast"),
        )
        .with_item(
            Field::new("ultracode", "Ultracode", FieldKind::Bool)
                .with_default(false)
                .with_session_option_key("ultracode"),
        );
    let mut schema = SettingsSchema::new().with_section(defaults);
    if let Some(config_dir) = config_dir {
        schema = schema.with_section(
            SettingsSection::new("files", "Claude's files")
                .with_description(
                    "Bruk's Claude keeps its login, settings and transcripts here, apart from Claude Code's ~/.claude.",
                )
                .with_item(InfoRow::new("config-dir", "Config folder", config_dir).with_monospace(true)),
        );
    }
    schema
}
