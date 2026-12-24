//! The hooks an agent module implements to fit the shared client to its agent.
//!
//! Every hook has a default that suits an agent following the protocol to the letter, so an
//! [`AcpAdapter`] only overrides what its agent does differently: the `_meta` it wants on each
//! session, where its system prompt goes, how it gets the repository's instructions, which mode a
//! sandbox mode maps to, events it reports in its own way, permission requests that need more
//! structure, what of the agent's tool lists it can't be held to, and errors it words differently.

use factory_module_api::{
    agent::{
        AgentError, AgentEvent, AuthEvent, McpServerConfig, PermissionRequest, SessionConfigOption,
        SessionStartRequest, ToolEvidence, offered_model,
    },
    services::LogLevel,
};
use serde_json::{Map, Value};

use super::{AgentInfo, RpcError, UrlOpening, url_events};
use crate::instructions::RepoInstructions;

/// Permission option ids that keep approving later actions, whatever kind the agent gives them:
/// Claude's `allow-with-updates` (allow similar commands in a folder), Codex's `allow_for_session`
/// and `accept_execpolicy_amendment` (a saved rule). They are reported as
/// [`AllowAlways`](factory_module_api::agent::PermissionOptionKind::AllowAlways), which the host
/// never picks on its own.
pub const PERSISTENT_OPTION_IDS: &[&str] = &[
    "allow-with-updates",
    "allow_for_session",
    "accept_execpolicy_amendment",
];

/// Config option ids agents use for reasoning effort: Claude's `effort`, Codex's
/// `reasoning_effort`, and Antigravity's `thought_level` (formerly `thinking_level`).
pub const EFFORT_OPTION_IDS: &[&str] = &[
    "effort",
    "reasoning_effort",
    "thinking_level",
    "thought_level",
];

/// How a session is being opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OpenKind {
    /// `session/new`.
    New,
    /// `session/load`, which replays the conversation.
    Load,
    /// `session/resume`, which doesn't.
    Resume,
}

impl OpenKind {
    /// The ACP method.
    pub fn method(self) -> &'static str {
        match self {
            Self::New => "session/new",
            Self::Load => "session/load",
            Self::Resume => "session/resume",
        }
    }
}

/// What a session is opened for, passed to the hooks that shape the request.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct SessionOpen<'a> {
    pub kind: OpenKind,
    pub request: &'a SessionStartRequest,
    pub agent: &'a AgentInfo,
}

/// A value for a session config option.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfigValue {
    /// One of a select option's values.
    Id(String),
    Bool(bool),
}

impl ConfigValue {
    /// The value from a settings value: booleans stay booleans, everything else is a value id.
    pub fn from_json(value: &Value) -> Option<Self> {
        match value {
            Value::Bool(value) => Some(Self::Bool(*value)),
            Value::String(value) => Some(Self::Id(value.clone())),
            Value::Number(value) => Some(Self::Id(value.to_string())),
            _ => None,
        }
    }

    /// The value as the agent's option list writes it.
    pub fn as_text(&self) -> String {
        match self {
            Self::Id(value) => value.clone(),
            Self::Bool(value) => value.to_string(),
        }
    }
}

impl From<&str> for ConfigValue {
    fn from(value: &str) -> Self {
        Self::Id(value.to_owned())
    }
}

impl From<String> for ConfigValue {
    fn from(value: String) -> Self {
        Self::Id(value)
    }
}

impl From<bool> for ConfigValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

/// A `session/set_config_option` call made after every `session/new`, `session/load` and
/// `session/resume`: some agents put their options back to the defaults when a session is
/// reopened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConfigSetting {
    pub option_id: String,
    pub value: ConfigValue,
    /// The session fails to open when the agent refuses the setting. Otherwise it opens with a
    /// warning.
    pub required: bool,
}

impl ConfigSetting {
    pub fn new(option_id: impl Into<String>, value: impl Into<ConfigValue>) -> Self {
        Self {
            option_id: option_id.into(),
            value: value.into(),
            required: false,
        }
    }

    /// A setting the session can't open without.
    pub fn required(option_id: impl Into<String>, value: impl Into<ConfigValue>) -> Self {
        Self {
            required: true,
            ..Self::new(option_id, value)
        }
    }
}

/// How an agent counts input tokens in a prompt response's usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InputTokens {
    /// Work it out from the total: when the total only adds up with cached tokens counted once,
    /// they are already part of the input.
    #[default]
    Detect,
    /// Input includes the cached tokens, which are taken off.
    IncludesCached,
    /// Input already leaves them out (Codex).
    ExcludesCached,
}

/// What a JSON-RPC error was the answer to, for [`AcpAdapter::classify_error`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct ErrorContext<'a> {
    pub method: &'a str,
    /// The session's MCP servers, by name.
    pub mcp_servers: &'a [String],
    /// The error came while opening a session rather than during a turn.
    pub opening: bool,
}

/// Transforms what one session reports, with state of its own (a tool call id it has decided to
/// hide, say). Made once per session by [`AcpAdapter::event_filter`].
pub trait EventFilter: Send {
    /// `update` is the raw `update` object of a `session/update` notification, `events` what the
    /// crate made of it. Return the events to report instead.
    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent>;

    /// Explicit MCP identity in a tool call or update, independent of its display title.
    fn mcp_tool_server(&self, _update: &Value) -> Option<String> {
        None
    }

    /// Tool metadata for the host only. Do not copy terminal fragments
    /// into the chat or treat them as individually redactable results.
    fn tool_evidence<'a>(&self, _update: &'a Value) -> Option<ToolEvidence<'a>> {
        None
    }

    /// The turn is ending, however it ends, once every update before the agent's answer has been
    /// through [`filter`](Self::filter): return the events to report before the turn's streams
    /// close and its usage is reported, such as ones `filter` held back until it knew what came
    /// after them. Nothing, by default.
    fn end_turn(&mut self) -> Vec<AgentEvent> {
        Vec::new()
    }
}

impl<F> EventFilter for F
where
    F: FnMut(&Value, Vec<AgentEvent>) -> Vec<AgentEvent> + Send,
{
    fn filter(&mut self, update: &Value, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        self(update, events)
    }
}

/// An agent's quirks. See the [module docs](self).
///
/// The hooks are called from the connection's threads and the host's, so implementations keep
/// any state behind a lock. Per-session state goes in an [`EventFilter`].
pub trait AcpAdapter: Send + Sync {
    /// The agent's name, for thread names, logs and error messages (`"Codex"`).
    fn label(&self) -> &str {
        "agent"
    }

    /// Whether to log a line the agent printed outside the protocol, and at what level. `None`
    /// drops it (Antigravity's Python `SyntaxWarning`s).
    fn stray_line_level(&self, _line: &str, _from_stderr: bool) -> Option<LogLevel> {
        Some(LogLevel::Debug)
    }

    /// `_meta` for `session/new`, `session/load` and `session/resume` (Claude's
    /// `claudeCode.options`, Codex's `mcpStartupAwaitTimeoutMs`).
    fn session_meta(&self, _open: &SessionOpen<'_>) -> Map<String, Value> {
        Map::new()
    }

    /// Whether Bruk's own MCP server
    /// ([`SessionStartRequest::bruk_mcp_server`]) goes in ACP `mcpServers` with the session's
    /// other servers, on every open: yes for Claude and Antigravity. Codex takes it in
    /// `CODEX_CONFIG` instead ([`crate::bruk_mcp::codex_server`]), where it can carry the
    /// approval mode, parallel calls and time limit an ACP entry can't.
    fn bruk_mcp_server_over_acp(&self) -> bool {
        true
    }

    /// Whether `server`, one of the session's MCP servers ([`SessionStartRequest::mcp_servers`]),
    /// goes in ACP `mcpServers` on every open: yes by default. Codex takes the ones the
    /// repository's own config also defines in `CODEX_CONFIG` instead, where Bruk's settings for
    /// them win over the repository's, which an ACP entry's can't (BRUK-156). A server left out
    /// here still counts as the session's when an error names it.
    fn mcp_server_over_acp(
        &self,
        _request: &SessionStartRequest,
        _server: &McpServerConfig,
    ) -> bool {
        true
    }

    /// Puts the session's system prompt into the request's params: Bruk's instructions, and the
    /// repository's when [`repo_instructions`](Self::repo_instructions) has Bruk read them. The
    /// default is ACP's own `systemPrompt: {mode: "append", content: [...]}`, which Claude and
    /// Codex read; Antigravity wants `_meta.antigravity.systemPrompt.append` instead (see
    /// [`merge_json`]).
    fn apply_system_prompt(&self, text: &str, params: &mut Map<String, Value>) {
        params.insert(
            "systemPrompt".to_owned(),
            serde_json::json!({
                "mode": "append",
                "content": [{ "type": "text", "text": text }],
            }),
        );
    }

    /// How the agent gets the repository's own instructions (`CLAUDE.md`, `AGENTS.md`) when a
    /// session includes them ([`SessionStartRequest::include_repo_instructions`]). By default Bruk
    /// adds none. The built-in modules let their agents read these files when included
    /// ([`RepoInstructions::loaded_when_included`]). An agent that can't load them returns
    /// [`RepoInstructions::read`], and on every open the client adds the file after Bruk's
    /// instructions in what [`apply_system_prompt`](Self::apply_system_prompt) gets. See
    /// [`crate::instructions`].
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::Unmanaged
    }

    /// The mode a session's [`SandboxMode`](factory_module_api::agent::SandboxMode) maps to, set as
    /// a required setting after every open (Claude starts sessions in `auto`, Codex in `agent`),
    /// and set again before any turn that finds the agent in another mode, so the step's mode
    /// always wins. [`crate::sandbox`] has the mapping for Claude, Codex and Antigravity. `None`
    /// leaves the agent's mode alone.
    fn session_mode(&self, _request: &SessionStartRequest) -> Option<String> {
        None
    }

    /// Adjusts a config option before the session exposes it (for example, omit modes
    /// that bypass the host's permission policy).
    fn refine_config_option(&self, _option: &mut SessionConfigOption) {}

    /// The config options to set after every open, besides the mode. The default sets the model,
    /// the reasoning effort and every [`config_overrides`](SessionStartRequest::config_overrides)
    /// entry the agent offers an option for; see [`default_config_settings`].
    fn config_settings(
        &self,
        request: &SessionStartRequest,
        options: &[SessionConfigOption],
    ) -> Vec<ConfigSetting> {
        default_config_settings(request, options)
    }

    /// `_meta` for `_session/steering` (`{"steering": {"idleBehavior": "promptRequired"}}` for
    /// Codex, so a note sent between turns isn't taken as a new prompt).
    fn steering_meta(&self) -> Option<Map<String, Value>> {
        None
    }

    /// A filter for one session's events.
    fn event_filter(&self, _request: &SessionStartRequest) -> Option<Box<dyn EventFilter>> {
        None
    }

    /// Option ids reported as `AllowAlways`; see [`PERSISTENT_OPTION_IDS`].
    fn persistent_option_ids(&self) -> &[&str] {
        PERSISTENT_OPTION_IDS
    }

    /// Adds what only the agent's own input says to a permission request:
    /// [`network_host`](PermissionRequest::network_host) for Claude's `SandboxNetworkAccess`,
    /// [`escapes_sandbox`](PermissionRequest::escapes_sandbox) for a Codex escalation. `raw` is
    /// the `session/request_permission` params.
    fn refine_permission(&self, _raw: &Value, request: PermissionRequest) -> PermissionRequest {
        request
    }

    /// In a read-only chat, identify the pending MCP call and supply its exact arguments
    /// for review. Called after [`Self::refine_permission`]. Without arguments the host
    /// refuses even classified changes.
    fn refine_mcp_approval(&self, _raw: &Value, _request: &mut PermissionRequest) {}

    /// A warning for a new session about what of its tool lists
    /// ([`SessionStartRequest::tool_policy`]) the agent can't be held to: what it does without
    /// asking, and rules Bruk can't check for it. [`crate::tools`] works it out for Claude, Codex
    /// and Antigravity. The default says nothing; the host still refuses every permission request
    /// the lists rule out.
    fn tool_policy_warning(&self, _request: &SessionStartRequest) -> Option<String> {
        None
    }

    /// The warnings for a new session about what of the repository's own settings, which a
    /// trusted session loads ([`SessionStartRequest::include_repo_instructions`]), can loosen it
    /// past Bruk's rules, or keep Bruk from seeing what it does, without the module being able to
    /// stop it: Claude's hooks that can approve tool calls or run commands, in a session that isn't
    /// read-only, and its skills and commands that allow tools while they run; Codex's rules, and
    /// the session's MCP servers the repository's config also defines, whose failed starts Bruk
    /// can't report. [`crate::sandbox`] works it out for Claude and Codex. The default says
    /// nothing.
    fn repository_settings_warnings(&self, _request: &SessionStartRequest) -> Vec<String> {
        Vec::new()
    }

    /// Whether costs the agent reports are worked out from list prices (Claude on a
    /// subscription).
    fn cost_is_estimate(&self) -> bool {
        false
    }

    /// How the agent counts input tokens.
    fn input_tokens(&self) -> InputTokens {
        InputTokens::Detect
    }

    /// Cumulative turn tokens from a usage update. The prompt answer takes
    /// precedence. Session occupancy must never be used as a fallback.
    fn turn_snapshot<'a>(&self, _meta: &'a Map<String, Value>) -> Option<&'a Value> {
        None
    }

    /// The model reported by the prompt response or an in-turn usage update.
    /// The selected model alone is not evidence of the served model.
    fn usage_model(&self, _response_meta: Option<&Map<String, Value>>) -> Option<String> {
        None
    }

    /// Turns an error the agent answered with into a structured [`AgentError`], before the
    /// generic rules (`-32000` is a sign-in, quota wording, a failing MCP server named in the
    /// message) run. `None` leaves it to them.
    fn classify_error(&self, _error: &RpcError, _context: &ErrorContext<'_>) -> Option<AgentError> {
        None
    }

    /// What to show for an `elicitation/create` URL request that arrives while signing in. The
    /// default shows a device code when the message holds one, and the URL otherwise; see
    /// [`default_elicitation_auth_events`].
    fn elicitation_auth_events(&self, url: &str, message: &str) -> Vec<AuthEvent> {
        default_elicitation_auth_events(url, message)
    }

    /// What to show for a line the agent prints (on stderr, or on stdout outside the protocol)
    /// while `authenticate` runs for `method_id`. Each URL is shown once per sign-in, however
    /// often it's printed.
    ///
    /// The default shows every URL in the line for the host to open
    /// ([`AuthEvent::open_url`]), which suits a login that prints its page and waits
    /// (Antigravity's Google login). An agent whose login opens the browser itself returns
    /// [`AuthEvent::already_opened_url`]s instead, so people don't get a second tab, and one
    /// whose URLs come by elicitation returns nothing; see [`crate::sign_in`].
    fn sign_in_output_events(
        &self,
        _method_id: &str,
        line: &str,
        _from_stderr: bool,
    ) -> Vec<AuthEvent> {
        url_events(line, UrlOpening::HostOpens)
    }

    /// A notification the crate doesn't handle itself.
    fn on_extension_notification(&self, _method: &str, _params: &Value) {}
}

/// An agent that follows the protocol to the letter: every hook keeps its default.
#[derive(Debug, Clone, Copy, Default)]
pub struct StandardAdapter;

impl AcpAdapter for StandardAdapter {}

/// The option among `options` with one of `ids`, or else the first in `category`.
pub(crate) fn find_option<'a>(
    options: &'a [SessionConfigOption],
    ids: &[&str],
    category: &str,
) -> Option<&'a SessionConfigOption> {
    options
        .iter()
        .find(|option| ids.contains(&option.id.as_str()))
        .or_else(|| {
            options
                .iter()
                .find(|option| option.category.as_deref() == Some(category))
        })
}

/// The value of the choice in `option`, the agent's model option, that stands for `model`
/// ([`offered_model`]).
pub(crate) fn offered_choice<'a>(option: &'a SessionConfigOption, model: &str) -> Option<&'a str> {
    let choices = option.choices.iter();
    offered_model(model, choices.map(|c| (c.value.as_str(), c.label.as_str())))
}

/// Whether the choice `option`, the agent's model option, is on stands for `model`
/// ([`offered_model`]).
pub(crate) fn is_on_model(option: &SessionConfigOption, model: &str) -> bool {
    let current = option.current_value.as_str();
    let choice = option.choices.iter().find(|c| c.value == current);
    let label = choice.map_or("", |c| c.label.as_str());
    offered_model(model, [(current, label)]).is_some()
}

/// The model, the reasoning effort and the overrides the agent has options for, in that order.
/// Settings the agent has no option for are left out.
///
/// A model named by its full version ID goes as the choice that stands for that version
/// ([`offered_model`]). [`AcpConnection::open_session`](super::AcpConnection::open_session) opens no
/// session that offers none.
pub fn default_config_settings(
    request: &SessionStartRequest,
    options: &[SessionConfigOption],
) -> Vec<ConfigSetting> {
    let mut settings = Vec::new();
    if let Some(model) = &request.model
        && let Some(option) = find_option(options, &["model"], "model")
    {
        let value = offered_choice(option, model).unwrap_or(model);
        settings.push(ConfigSetting::new(option.id.clone(), value));
    }
    if let Some(effort) = &request.reasoning_effort
        && let Some(option) = find_option(options, EFFORT_OPTION_IDS, "thought_level")
    {
        settings.push(ConfigSetting::new(option.id.clone(), effort.clone()));
    }
    for (key, value) in &request.config_overrides {
        let Some(value) = ConfigValue::from_json(value) else {
            continue;
        };
        if options.iter().any(|option| option.id == *key)
            && !settings.iter().any(|setting| setting.option_id == *key)
        {
            settings.push(ConfigSetting::new(key.clone(), value));
        }
    }
    settings
}

/// Finds a one-time code in an elicitation message: a word of letters and digits on either side of
/// a dash (`ABCD-1234`), at least four characters each, with at least one digit or upper-case
/// letter so ordinary hyphenated words don't count.
pub fn find_device_code(message: &str) -> Option<String> {
    message
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ':' | ',' | '(' | ')'))
        .map(|word| word.trim_end_matches(['.', '!', '?', ';']))
        .find(|word| {
            let Some((left, right)) = word.split_once('-') else {
                return false;
            };
            let part = |part: &str| {
                part.len() >= 4
                    && part.chars().all(|c| c.is_ascii_alphanumeric())
                    && part
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            };
            part(left) && part(right)
        })
        .map(str::to_owned)
}

/// A device code and where to enter it when the message holds one, otherwise the URL to open,
/// followed by the message itself.
pub fn default_elicitation_auth_events(url: &str, message: &str) -> Vec<AuthEvent> {
    let mut events = match find_device_code(message) {
        Some(code) => vec![AuthEvent::DeviceCode {
            code,
            verification_url: url.to_owned(),
        }],
        None => vec![AuthEvent::open_url(url)],
    };
    if !message.trim().is_empty() {
        events.push(AuthEvent::Status {
            message: message.trim().to_owned(),
        });
    }
    events
}

/// Merges `patch` into `target`: objects key by key, recursively; anything else replaces what was
/// there. For adapters that add to `_meta`.
pub fn merge_json(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                merge_json(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, patch) => *target = patch,
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::{agent::SandboxMode, services::SessionEnvToken};
    use serde_json::json;

    use super::*;

    fn option(id: &str, category: Option<&str>) -> SessionConfigOption {
        let option = SessionConfigOption::new(id, id, "");
        match category {
            Some(category) => option.with_category(category),
            None => option,
        }
    }

    #[test]
    fn default_settings_follow_the_options_the_agent_offers() {
        let request =
            SessionStartRequest::new("/w", SandboxMode::ReadOnly, SessionEnvToken::new("t"))
                .with_model("haiku")
                .with_reasoning_effort("high")
                .with_config_override("fast", true)
                .with_config_override("unknown", "x");
        let options = [
            option("model", Some("model")),
            option("thinking_level", None),
            option("fast", None),
        ];
        let settings = default_config_settings(&request, &options);
        assert_eq!(
            settings,
            [
                ConfigSetting::new("model", "haiku"),
                ConfigSetting::new("thinking_level", "high"),
                ConfigSetting::new("fast", true),
            ]
        );

        let by_category = [option("level", Some("thought_level"))];
        assert_eq!(
            default_config_settings(&request, &by_category),
            [ConfigSetting::new("level", "high")]
        );
        assert!(default_config_settings(&request, &[]).is_empty());
    }

    #[test]
    fn device_codes_are_found_in_messages() {
        assert_eq!(
            find_device_code("Enter the code ABCD-1234 at the page.").as_deref(),
            Some("ABCD-1234")
        );
        assert_eq!(
            find_device_code("Use code \"WXYZ-QRST\" to sign in").as_deref(),
            Some("WXYZ-QRST")
        );
        assert_eq!(find_device_code("a well-known sign-in page"), None);
        assert_eq!(find_device_code("AB-12"), None);

        assert_eq!(
            default_elicitation_auth_events("https://auth.example.com/device", "Code: ABCD-1234"),
            [
                AuthEvent::DeviceCode {
                    code: "ABCD-1234".into(),
                    verification_url: "https://auth.example.com/device".into()
                },
                AuthEvent::Status {
                    message: "Code: ABCD-1234".into()
                }
            ]
        );
        assert_eq!(
            default_elicitation_auth_events("https://example.com/oauth", ""),
            [AuthEvent::open_url("https://example.com/oauth")]
        );
    }

    #[test]
    fn json_merges_objects_recursively() {
        let mut target = json!({ "a": { "b": 1, "c": 2 }, "d": 3 });
        merge_json(&mut target, json!({ "a": { "c": 4, "e": 5 }, "d": [6] }));
        assert_eq!(target, json!({ "a": { "b": 1, "c": 4, "e": 5 }, "d": [6] }));
    }
}
