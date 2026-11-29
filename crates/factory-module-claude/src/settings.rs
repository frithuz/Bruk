//! The agent's settings page.
//!
//! The defaults a step or chat can override: the model, the effort, and Claude's `fast` and
//! `ultracode` switches. Bruk sets each with `session/set_config_option` after every
//! `session/new`, `session/load` and `session/resume`, when the adapter offers the option. The
//! mode isn't here: the step's or chat's sandbox mode decides it.
//!
//! Also how long Claude waits for an MCP server to start (`MCP_TIMEOUT`), which the adapter is
//! started with.

use factory_module_api::{
    ModuleContext,
    services::SettingsScope,
    settings::{Field, FieldKind, InfoRow, SelectChoice, SettingsSchema, SettingsSection},
};

use crate::home::DEFAULT_MCP_TIMEOUT_MS;

/// The field holding `MCP_TIMEOUT`, in milliseconds.
pub(crate) const MCP_TIMEOUT_FIELD: &str = "mcp_timeout_ms";

/// The range the page accepts for `MCP_TIMEOUT`: a second to five minutes.
const MCP_TIMEOUT_RANGE: (i64, i64) = (1_000, 300_000);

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
    let mcp = SettingsSection::new("mcp", "MCP servers").with_item(
        Field::new(
            MCP_TIMEOUT_FIELD,
            "Start timeout (ms)",
            FieldKind::integer(Some(MCP_TIMEOUT_RANGE.0), Some(MCP_TIMEOUT_RANGE.1)),
        )
        .with_description(
            "How long Claude waits for each MCP server to start before it carries on without it (MCP_TIMEOUT). Claude's own default is 30 seconds.",
        )
        .with_default(DEFAULT_MCP_TIMEOUT_MS),
    );
    let mut schema = SettingsSchema::new()
        .with_section(defaults)
        .with_section(mcp);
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

/// `MCP_TIMEOUT` from the settings page, or the default when it isn't set or doesn't fit.
pub(crate) fn mcp_timeout_ms(ctx: &ModuleContext) -> u64 {
    ctx.settings()
        .load(SettingsScope::Global)
        .ok()
        .and_then(|values| values.get(MCP_TIMEOUT_FIELD)?.as_i64())
        .filter(|ms| (MCP_TIMEOUT_RANGE.0..=MCP_TIMEOUT_RANGE.1).contains(ms))
        .and_then(|ms| u64::try_from(ms).ok())
        .unwrap_or(DEFAULT_MCP_TIMEOUT_MS)
}
