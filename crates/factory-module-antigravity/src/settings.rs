//! The agent's settings page.
//!
//! The defaults a step or chat can override: the model and the thinking level, which Bruk sets
//! with `session/set_config_option` after every `session/new` and `session/load`. Neither has a
//! default of its own: the server picks the account's default model, and the models and thinking
//! levels it offers depend on the sign-in. With a Google login they come from Google, and the
//! levels are `low` to `max` with `xhigh`; with an API key or Agent Platform they're a fixed
//! list with `extra_high`. So both fields offer what the agent's last check read from a session
//! ([`SessionChoices`]), and the lists here only stand in until then (BRUK-138). The mode isn't
//! here: the step's or chat's sandbox mode decides it.
//!
//! Also the Google Cloud project and location that Gemini Enterprise and Agent Platform sign in
//! against, which go in the server's `settings.json`, and where Bruk keeps the server's files.

use factory_acp::choices::SessionChoices;
use factory_module_api::{
    ModuleContext,
    services::SettingsScope,
    settings::{Field, FieldKind, InfoRow, SelectChoice, SettingsSchema, SettingsSection},
};
use serde_json::Value;

use crate::home::GoogleCloud;

pub(crate) const MODEL_FIELD: &str = "model";
pub(crate) const THINKING_FIELD: &str = "thinking_level";
pub(crate) const GCP_PROJECT_FIELD: &str = "gcp_project";
pub(crate) const GCP_LOCATION_FIELD: &str = "gcp_location";

/// The model families the server's `model` option offers (it picks the thinking level apart), by
/// value and name, until a check reads them from a session. Others can be typed in.
pub const MODELS: &[(&str, &str)] = &[
    ("gemini-3.8-flash", "Gemini 3.8 Flash"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-4-carbon", "Gemini 4 Carbon"),
    ("gemini-4-argon", "Gemini 4 Argon"),
    ("gemini-3.7-flash", "Gemini 3.7 Flash"),
    ("gemini-3.6-flash", "Gemini 3.6 Flash"),
    ("gemini-3.5-flash", "Gemini 3.5 Flash"),
    ("gemini-3.1-pro", "Gemini 3.1 Pro"),
];

/// The values of the server's `thinking_level` option with an API key or Agent Platform, until a
/// check reads them from a session. Not every model offers every level.
pub(crate) const THINKING_LEVELS: &[(&str, &str)] = &[
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("extra_high", "Extra high"),
];

/// The models the agent offers: as its last check read them from a session, or the fixed list.
pub(crate) fn models(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.models_or(|| choices(MODELS))
}

/// The thinking levels the agent offers: as its last check read them from a session, or the fixed
/// list.
pub(crate) fn thinking_levels(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.efforts_or(|| choices(THINKING_LEVELS))
}

fn choices(values: &[(&str, &str)]) -> Vec<SelectChoice> {
    values
        .iter()
        .map(|(value, label)| SelectChoice::new(*value, *label))
        .collect()
}

/// The page: the session defaults, offering what `offered` has, the Google Cloud project, and
/// where the server's files are.
pub(crate) fn schema(home: Option<&str>, offered: &SessionChoices) -> SettingsSchema {
    let defaults = SettingsSection::new("defaults", "Defaults")
        .with_description(
            "Used unless a step or chat chooses otherwise. Left empty, Antigravity uses its own default for your account.",
        )
        .with_item(
            Field::new(
                MODEL_FIELD,
                "Model",
                FieldKind::Choice {
                    options: models(offered),
                    allow_custom: true,
                },
            )
            .with_session_option_key("model"),
        )
        .with_item(
            Field::new(
                THINKING_FIELD,
                "Thinking level",
                FieldKind::choice(thinking_levels(offered)),
            )
            .with_description("How much the model thinks before it answers. Not every model offers every level.")
            .with_session_option_key("reasoning_effort"),
        );
    let cloud = SettingsSection::new("google-cloud", "Google Cloud")
        .with_description(
            "For signing in with Gemini Enterprise or Agent Platform. Google login doesn't need them.",
        )
        .with_item(Field::new(GCP_PROJECT_FIELD, "Project", FieldKind::text()))
        .with_item(
            Field::new(GCP_LOCATION_FIELD, "Location", FieldKind::text())
                .with_description("A Google Cloud region, such as us-central1, or global."),
        );
    let mut schema = SettingsSchema::new()
        .with_section(defaults)
        .with_section(cloud);
    if let Some(home) = home {
        schema = schema.with_section(
            SettingsSection::new("files", "Antigravity's files")
                .with_description(
                    "Bruk runs Antigravity with this folder as its GEMINI_HOME, apart from your ~/.gemini: its settings, MCP servers, hooks and conversations stay there.",
                )
                .with_item(InfoRow::new("gemini-home", "GEMINI_HOME", home).with_monospace(true)),
        );
    }
    schema
}

/// The Google Cloud project and location the settings page has, trimmed, empty ones left out.
pub(crate) fn google_cloud(ctx: &ModuleContext) -> GoogleCloud {
    let values = ctx
        .settings()
        .load(SettingsScope::Global)
        .unwrap_or_default();
    let text = |key: &str| {
        values
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    GoogleCloud {
        project: text(GCP_PROJECT_FIELD),
        location: text(GCP_LOCATION_FIELD),
    }
}
