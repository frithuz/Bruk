//! The agent's settings page.
//!
//! The defaults a step or chat can override: the model, the effort, and Claude's `fast` and
//! `ultracode` switches. Bruk sets each with `session/set_config_option` after every
//! `session/new`, `session/load` and `session/resume`, when the adapter offers the option. The
//! model and effort fields offer what the agent's last check read from a session
//! ([`SessionChoices`]); the lists here only stand in until then (BRUK-138). The mode isn't here:
//! the step's or chat's sandbox mode decides it.
//!
//! Also how long Claude waits for an MCP server to start (`MCP_TIMEOUT`), and what signing in with
//! Amazon Bedrock or Google Vertex AI needs (the region, the AWS profile, the Google Cloud project),
//! which the adapter is started with.

use factory_acp::choices::SessionChoices;
use factory_module_api::{
    ModuleContext,
    services::SettingsScope,
    settings::{Field, FieldKind, InfoRow, SelectChoice, SettingsSchema, SettingsSection},
};

use crate::home::DEFAULT_MCP_TIMEOUT_MS;

/// The field holding `MCP_TIMEOUT`, in milliseconds.
pub(crate) const MCP_TIMEOUT_FIELD: &str = "mcp_timeout_ms";

/// The fields Amazon Bedrock's sign-in reads: `AWS_REGION` and `AWS_PROFILE`.
pub(crate) const BEDROCK_REGION_FIELD: &str = "bedrock_region";
pub(crate) const BEDROCK_PROFILE_FIELD: &str = "bedrock_profile";

/// The fields Google Vertex AI's sign-in reads: `ANTHROPIC_VERTEX_PROJECT_ID` and `CLOUD_ML_REGION`.
pub(crate) const VERTEX_PROJECT_FIELD: &str = "vertex_project";
pub(crate) const VERTEX_REGION_FIELD: &str = "vertex_region";

/// The range the page accepts for `MCP_TIMEOUT`: a second to five minutes.
const MCP_TIMEOUT_RANGE: (i64, i64) = (1_000, 300_000);

/// The models Claude's `model` option offers until a check reads them from a session. Others can
/// be typed in.
pub(crate) const MODELS: &[(&str, &str)] = &[
    ("default", "Default (Opus)"),
    ("opus", "Opus"),
    ("fable", "Fable"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

/// The values of Claude's `effort` option until a check reads them from a session.
pub(crate) const EFFORTS: &[(&str, &str)] = &[
    ("default", "Default"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
];

/// The model sessions use unless a step, chat or the page says otherwise, when Claude offers it.
const DEFAULT_MODEL: &str = "default";

/// The effort sessions use unless a step, chat or the page says otherwise, when Claude offers it.
const DEFAULT_EFFORT: &str = "default";

/// The models Claude offers: as its last check read them from a session, or the fixed list.
pub(crate) fn models(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.models_or(|| choices(MODELS))
}

/// The effort levels Claude offers: as its last check read them from a session, or the fixed list.
pub(crate) fn efforts(offered: &SessionChoices) -> Vec<SelectChoice> {
    offered.efforts_or(|| choices(EFFORTS))
}

fn choices(values: &[(&str, &str)]) -> Vec<SelectChoice> {
    values
        .iter()
        .map(|(value, label)| SelectChoice::new(*value, *label))
        .collect()
}

fn text_field(id: &str, label: &str, placeholder: &str, description: &str) -> Field {
    Field::new(
        id,
        label,
        FieldKind::Text {
            placeholder: Some(placeholder.to_owned()),
            multiline: false,
        },
    )
    .with_description(description)
}

/// `field` with `default` when `choices` has it: one Claude doesn't offer isn't the page's default.
fn default_if_offered(field: Field, choices: &[SelectChoice], default: &str) -> Field {
    if choices.iter().any(|choice| choice.value == default) {
        field.with_default(default)
    } else {
        field
    }
}

/// The page: the session defaults, offering what `offered` has (each with its default when Claude
/// offers it), the MCP start timeout, what the Bedrock and Vertex sign-ins need, and where Bruk
/// keeps Claude's own files.
pub(crate) fn schema(config_dir: Option<&str>, offered: &SessionChoices) -> SettingsSchema {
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
    let effort = Field::new("effort", "Effort", FieldKind::choice(efforts.clone()))
        .with_description("How much Claude thinks before it answers.")
        .with_session_option_key("reasoning_effort");
    let defaults = SettingsSection::new("defaults", "Defaults")
        .with_description("Used unless a step or chat chooses otherwise.")
        .with_item(default_if_offered(model, &models, DEFAULT_MODEL))
        .with_item(default_if_offered(effort, &efforts, DEFAULT_EFFORT))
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
    let bedrock = SettingsSection::new("bedrock", "Amazon Bedrock")
        .with_description(
            "Used when Claude signs in with Amazon Bedrock. Claude finds your AWS credentials as the AWS CLI does, in ~/.aws.",
        )
        .with_item(text_field(
            BEDROCK_REGION_FIELD,
            "Region",
            "us-east-1",
            "The AWS region Claude sends its requests to (AWS_REGION).",
        ))
        .with_item(text_field(
            BEDROCK_PROFILE_FIELD,
            "Profile",
            "default",
            "The profile in ~/.aws/config to use (AWS_PROFILE). Leave it empty for your default credentials.",
        ));
    let vertex = SettingsSection::new("vertex", "Google Vertex AI")
        .with_description(
            "Used when Claude signs in with Google Vertex AI. Claude uses your application default credentials, from gcloud auth application-default login.",
        )
        .with_item(text_field(
            VERTEX_PROJECT_FIELD,
            "Project ID",
            "my-project",
            "The Google Cloud project Claude's requests are billed to (ANTHROPIC_VERTEX_PROJECT_ID).",
        ))
        .with_item(text_field(
            VERTEX_REGION_FIELD,
            "Region",
            "global",
            "Where Claude sends its requests, such as global or us-east5 (CLOUD_ML_REGION).",
        ));
    let mut schema = SettingsSchema::new()
        .with_section(defaults)
        .with_section(mcp)
        .with_section(bedrock)
        .with_section(vertex);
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

/// What the settings page holds in the text field `id`, trimmed; `None` when it's empty.
pub(crate) fn text(ctx: &ModuleContext, id: &str) -> Option<String> {
    ctx.settings()
        .load(SettingsScope::Global)
        .ok()?
        .get(id)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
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
