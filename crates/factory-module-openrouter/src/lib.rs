//! Bruk's OpenRouter module (`bruk.openrouter`, step type `model_call`).
//!
//! [OpenRouter](https://openrouter.ai) reaches many providers' models through one API, billed to
//! one account. The module adds two things:
//!
//! - **A settings pane**, under it in Preferences › Modules: the API key, picked from Bruk's
//!   secrets so it's never typed into the page; the model steps use unless they name one
//!   ([`DEFAULT_MODEL`] to start with, which lets OpenRouter pick); notes about spend for whoever
//!   sets Bruk up; and *Test Connection*, which asks OpenRouter about the key and shows its name,
//!   what it has used and what it may still spend.
//! - **The *Model call* step type** (`uses: bruk.openrouter/model_call`): one prompt, with an
//!   optional system prompt, to one model, answered as text or as JSON (any JSON object, or one
//!   that matches a JSON Schema). The reply is the step's output, and its tokens and cost, as
//!   OpenRouter reports them, count toward the run's cost and the project's per-run budget. A step
//!   can name its own model and pick its own key.
//!
//! A key OpenRouter refuses, an account out of credits, and a picked key that was deleted from
//! Bruk's secrets each leave an Inbox › Setup item, until a call with that key works again. A step
//! that runs with no key picked leaves one too, until a key is picked on the settings pane or a
//! call with one works.
//!
//! Everything goes through `factory-module-api`, as a module from outside Bruk would: requests
//! go through the host's HTTP service, limited to [`API_HOST`], and the key comes from its
//! secrets service, which removes it from everything the module logs or reports.

mod api;
mod key;
mod notices;
mod pane;
mod step;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use factory_module_api::{
    Capability, Module, ModuleId, ModuleManifest, ModuleSettingsHandler, StepTypeId,
    steps::WorkflowStepHandler,
};

pub use pane::OpenRouterSettings;
pub use step::ModelCall;

/// The module's id, which names its settings, notifications and log category.
pub const MODULE_ID: &str = "bruk.openrouter";

/// The step type's id: workflows name it `bruk.openrouter/model_call`.
pub const STEP_TYPE_ID: &str = "model_call";

/// The only host the module reaches.
pub const API_HOST: &str = "openrouter.ai";

/// OpenRouter's API.
pub const API_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// The model a call uses when neither its step nor the settings pane names one: OpenRouter's
/// router, which picks a model for the prompt.
pub const DEFAULT_MODEL: &str = "openrouter/auto";

/// Where people create and revoke OpenRouter keys.
pub const KEYS_URL: &str = "https://openrouter.ai/settings/keys";

/// Where people buy OpenRouter credits.
pub const CREDITS_URL: &str = "https://openrouter.ai/settings/credits";

/// The ids of the settings pane's fields and button, as Bruk stores the pane's values.
pub mod settings {
    /// The key model calls use unless a step picks its own (a secret picker field).
    pub const API_KEY: &str = "api_key";
    /// The model steps use unless they name one.
    pub const DEFAULT_MODEL: &str = "default_model";
    /// Notes about spend, for people; the module doesn't read them.
    pub const SPEND_NOTES: &str = "spend_notes";
    /// The *Test Connection* button.
    pub const TEST_CONNECTION: &str = "test_connection";
}

/// The inputs of a *Model call* step: the keys its `with:` may set.
pub mod inputs {
    /// What the model is asked (required).
    pub const PROMPT: &str = "prompt";
    /// Instructions the model gets before the prompt.
    pub const SYSTEM: &str = "system";
    /// The model, overriding the settings pane's.
    pub const MODEL: &str = "model";
    /// [`FORMAT_TEXT`] or [`FORMAT_JSON`].
    pub const OUTPUT_FORMAT: &str = "output_format";
    /// With [`FORMAT_JSON`], a JSON Schema the reply has to match.
    pub const JSON_SCHEMA: &str = "json_schema";
    pub const TEMPERATURE: &str = "temperature";
    pub const MAX_TOKENS: &str = "max_tokens";
    /// A key for this step only, overriding the settings pane's (a secret picker field).
    pub const API_KEY: &str = "api_key";
    /// The reply as the model writes it.
    pub const FORMAT_TEXT: &str = "text";
    /// The reply as JSON, checked before the step succeeds.
    pub const FORMAT_JSON: &str = "json";
}

/// The outputs of a *Model call* step besides its summary (the reply, `steps.<id>.output`).
pub mod outputs {
    /// The model that answered, as OpenRouter names it (with `openrouter/auto`, the one it
    /// picked).
    pub const MODEL: &str = "model";
    /// With JSON output, the reply's JSON, compact.
    pub const JSON: &str = "json";
    /// Why the reply ended: `stop`, `length` (the token limit), `content_filter`, ...
    pub const FINISH_REASON: &str = "finish_reason";
    pub const PROMPT_TOKENS: &str = "prompt_tokens";
    pub const COMPLETION_TOKENS: &str = "completion_tokens";
    /// What the call cost, in US dollars, as OpenRouter reports it.
    pub const COST: &str = "cost";
}

/// The OpenRouter module.
pub struct OpenRouterModule {
    settings: Arc<OpenRouterSettings>,
    model_call: Arc<ModelCall>,
}

impl OpenRouterModule {
    pub fn new() -> Self {
        Self {
            settings: Arc::new(OpenRouterSettings::new()),
            model_call: Arc::new(ModelCall::new()),
        }
    }
}

impl Default for OpenRouterModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for OpenRouterModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static(MODULE_ID),
            "OpenRouter",
            env!("CARGO_PKG_VERSION"),
        )
        .with_description(
            "One prompt to a model as a workflow step, through OpenRouter, with your OpenRouter key picked from Bruk's secrets and each call's cost counted toward the run's budget.",
        )
        .with_homepage_url("https://openrouter.ai")
        .with_capability(Capability::network([API_HOST]))
        .with_capability(Capability::Settings)
        .with_capability(Capability::Secrets)
        .with_capability(Capability::Notifications)
        .with_settings_pane()
        .with_step_type(StepTypeId::from_static(STEP_TYPE_ID))
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(self.settings.clone())
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![self.model_call.clone()]
    }
}

/// The text setting `id`, trimmed; `None` when it isn't set or is blank.
pub(crate) fn setting_text<'a>(
    values: &'a factory_module_api::settings::SettingsMap,
    id: &str,
) -> Option<&'a str> {
    values
        .get(id)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Whether `model` reads as an OpenRouter model id (`<provider>/<model>`, such as
/// [`DEFAULT_MODEL`]); the error reads after the field's label.
pub fn check_model_id(model: &str) -> Result<(), String> {
    let model = model.trim();
    if model.is_empty() {
        return Err("is required".to_owned());
    }
    let well_formed = !model.chars().any(char::is_whitespace)
        && model
            .split_once('/')
            .is_some_and(|(provider, name)| !provider.is_empty() && !name.is_empty());
    if well_formed {
        Ok(())
    } else {
        Err(format!(
            "has to be an OpenRouter model id (`<provider>/<model>`, such as {DEFAULT_MODEL})"
        ))
    }
}
