//! OpenRouter's API: one chat completion, and what a key may spend.

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    agent::UsageReport,
    secret::SecretString,
    services::{HttpError, HttpRequest, HttpResponse, LogLevel, diagnostic_id},
    steps::{StepExecRequest, StepLogSink},
    telemetry::Outcome,
};
use serde_json::{Value, json};

use crate::API_BASE_URL;

/// How long one model call may take, the model's whole reply included.
pub(crate) const CALL_TIMEOUT_SECS: u64 = 600;

/// How long asking OpenRouter about a key may take.
const KEY_TIMEOUT_SECS: u64 = 30;

/// The largest reply read. A streamed reply carries each piece of text in an event of its own,
/// so it is several times the size of the text.
const MAX_REPLY_BYTES: u64 = 32 * 1024 * 1024;

/// The name OpenRouter shows for Bruk's requests in the account's activity.
const APP_TITLE: &str = "Bruk";

/// What a reply has to be.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ReplyFormat {
    Text,
    /// Any JSON object.
    Json,
    /// JSON that matches this schema (OpenRouter's structured outputs).
    JsonSchema(Value),
}

/// One prompt for one model.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ChatRequest {
    pub(crate) model: String,
    pub(crate) system: Option<String>,
    pub(crate) prompt: String,
    pub(crate) temperature: Option<f64>,
    pub(crate) max_tokens: Option<u64>,
    pub(crate) format: ReplyFormat,
}

impl ChatRequest {
    /// The request's body.
    ///
    /// The reply is streamed: the host reads it to the end either way, but a stream arrives as
    /// the model writes it, with OpenRouter's keep-alive comments while it thinks, so Stop ends
    /// the call between two of its events instead of once the whole reply is in. A JSON reply
    /// only goes to providers that honour `response_format`.
    pub(crate) fn body(&self) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &self.system {
            messages.push(json!({ "role": "system", "content": system }));
        }
        messages.push(json!({ "role": "user", "content": self.prompt }));
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "stream": true,
        });
        if let Some(temperature) = self.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = self.max_tokens {
            body["max_tokens"] = json!(max_tokens);
        }
        let response_format = match &self.format {
            ReplyFormat::Text => None,
            ReplyFormat::Json => Some(json!({ "type": "json_object" })),
            ReplyFormat::JsonSchema(schema) => Some(json!({
                "type": "json_schema",
                "json_schema": { "name": "reply", "strict": true, "schema": schema },
            })),
        };
        if let Some(format) = response_format {
            body["response_format"] = format;
            body["provider"] = json!({ "require_parameters": true });
        }
        body
    }
}

/// A model's reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Completion {
    /// The model that answered, as OpenRouter names it; empty when it didn't say.
    pub(crate) model: String,
    pub(crate) content: String,
    pub(crate) finish_reason: Option<String>,
    pub(crate) usage: Option<Usage>,
}

/// What a call used, as OpenRouter reports it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Usage {
    /// The prompt's tokens, cached ones included.
    pub(crate) prompt_tokens: u64,
    /// The reply's tokens, reasoning included.
    pub(crate) completion_tokens: u64,
    pub(crate) cached_tokens: u64,
    pub(crate) cache_write_tokens: u64,
    pub(crate) reasoning_tokens: u64,
    /// What OpenRouter charged, in credits (US dollars).
    pub(crate) cost: Option<f64>,
    /// What the provider charged on top, when the account used its own key with it (BYOK).
    pub(crate) upstream_cost: Option<f64>,
}

impl Usage {
    fn from_json(usage: &Value) -> Self {
        let count = |value: &Value| value.as_u64().unwrap_or(0);
        let byok = usage["is_byok"].as_bool().unwrap_or(false);
        Self {
            prompt_tokens: count(&usage["prompt_tokens"]),
            completion_tokens: count(&usage["completion_tokens"]),
            cached_tokens: count(&usage["prompt_tokens_details"]["cached_tokens"]),
            cache_write_tokens: count(&usage["prompt_tokens_details"]["cache_write_tokens"]),
            reasoning_tokens: count(&usage["completion_tokens_details"]["reasoning_tokens"]),
            cost: usage["cost"].as_f64(),
            upstream_cost: byok
                .then(|| usage["cost_details"]["upstream_inference_cost"].as_f64())
                .flatten(),
        }
    }

    /// What the call cost in all, in US dollars: OpenRouter's charge, and the provider's own when
    /// the account used its own key. `None` when OpenRouter didn't say.
    pub(crate) fn total_cost(&self) -> Option<f64> {
        let cost = self.cost?;
        Some(cost + self.upstream_cost.unwrap_or(0.0))
    }

    /// The usage as Bruk counts it, each token once: the cached tokens apart from the prompt's,
    /// the reasoning apart from the reply's.
    pub(crate) fn report(&self, model: &str) -> UsageReport {
        let mut report = UsageReport::default()
            .with_input_tokens(
                self.prompt_tokens
                    .saturating_sub(self.cached_tokens)
                    .saturating_sub(self.cache_write_tokens),
            )
            .with_cache_read_tokens(self.cached_tokens)
            .with_cache_write_tokens(self.cache_write_tokens)
            .with_output_tokens(self.completion_tokens.saturating_sub(self.reasoning_tokens))
            .with_reasoning_tokens(self.reasoning_tokens);
        if !model.is_empty() {
            report = report.with_model(model);
        }
        if let Some(cost) = self.total_cost() {
            report = report.with_cost_micros(dollars_to_micros(cost));
        }
        report
    }
}

/// `dollars` in millionths of a dollar, rounded; never below zero.
pub(crate) fn dollars_to_micros(dollars: f64) -> u64 {
    if dollars.is_finite() && dollars > 0.0 {
        (dollars * 1_000_000.0).round() as u64
    } else {
        0
    }
}

/// What OpenRouter says about a key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyInfo {
    /// The key's name on OpenRouter.
    pub(crate) label: Option<String>,
    /// Credits the key has used, in US dollars.
    pub(crate) usage: Option<f64>,
    /// The most the key may spend, in US dollars; `None` when it has no limit.
    pub(crate) limit: Option<f64>,
    pub(crate) limit_remaining: Option<f64>,
    /// The account has never bought credits.
    pub(crate) is_free_tier: bool,
}

/// Why a call didn't give a reply.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ApiError {
    /// The request got no answer: OpenRouter couldn't be reached, didn't answer in time, or the
    /// call was cancelled.
    Http(HttpError),
    /// OpenRouter answered with an error.
    Status { status: u16, message: String },
    /// The model failed while it wrote its reply, after OpenRouter had answered.
    Generation { message: String },
    /// The answer wasn't what OpenRouter sends.
    Decode { message: String },
}

impl ApiError {
    /// What went wrong, for people.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Http(HttpError::Cancelled) => "cancelled".to_owned(),
            Self::Http(HttpError::TimedOut { .. }) => {
                "OpenRouter didn't answer in time.".to_owned()
            }
            Self::Http(HttpError::Network { message, .. }) => {
                format!("Couldn't reach OpenRouter: {message}")
            }
            Self::Http(other) => other.to_string(),
            Self::Status { status, message } => match status {
                401 => format!("OpenRouter didn't accept the API key: {message}"),
                402 => format!("The OpenRouter account or key is out of credits: {message}"),
                403 => format!("OpenRouter refused the request: {message}"),
                400 | 404 | 422 => format!("OpenRouter couldn't use the request: {message}"),
                408 => format!("The model didn't answer in time: {message}"),
                429 => format!("OpenRouter is rate limiting this key: {message}"),
                502..=504 => format!("The model isn't available right now: {message}"),
                _ => format!("OpenRouter answered with HTTP {status}: {message}"),
            },
            Self::Generation { message } => {
                format!("The model failed while it wrote its reply: {message}")
            }
            Self::Decode { message } => format!("Couldn't read OpenRouter's answer: {message}"),
        }
    }

    /// Whether OpenRouter took the call and it didn't work out: the account is out of credits,
    /// the request was refused or rate limited, the model was down, failed or too slow. The same
    /// call may work later, so a step reports it as failed work, for a loop to try again. The
    /// rest (a key or request OpenRouter can't use, no answer at all) mean the step couldn't run.
    pub(crate) fn is_refusal(&self) -> bool {
        match self {
            Self::Status { status, .. } => !matches!(status, 400 | 401 | 404 | 422),
            Self::Generation { .. } | Self::Http(HttpError::TimedOut { .. }) => true,
            Self::Http(_) | Self::Decode { .. } => false,
        }
    }

    /// The error for a call that couldn't run: a request OpenRouter can't use is the caller's
    /// input, the rest are OpenRouter's.
    pub(crate) fn into_module_error(self) -> ModuleError {
        match &self {
            Self::Http(HttpError::Cancelled) => ModuleError::Cancelled,
            Self::Status {
                status: 400 | 401 | 404 | 422,
                ..
            } => ModuleError::invalid_input(self.describe()),
            _ => ModuleError::other(self.describe()),
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        matches!(self, Self::Http(HttpError::Cancelled))
    }

    pub(crate) fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }
}

fn authorized(request: HttpRequest, key: &SecretString) -> HttpRequest {
    request
        .with_header("Authorization", format!("Bearer {}", key.expose().trim()))
        .with_header("X-Title", APP_TITLE)
}

/// Asks `request.model` for a reply, with `key`.
pub(crate) fn complete(
    ctx: &ModuleContext,
    key: &SecretString,
    request: &ChatRequest,
    step: &StepExecRequest,
    log: &dyn StepLogSink,
    cancel: &CancelToken,
) -> Result<Completion, ApiError> {
    let http = authorized(
        HttpRequest::post(format!("{API_BASE_URL}/chat/completions")),
        key,
    )
    .with_json(&request.body())
    .with_timeout_secs(CALL_TIMEOUT_SECS)
    .with_max_bytes(MAX_REPLY_BYTES);
    let start = std::time::Instant::now();
    let mut observation = log.model_request(&request.model);
    let response = ctx.http().send(http, cancel);
    // The host returns a buffered body. Its arrival measures the full
    // transfer. Parsing SSE chunks here cannot measure first-token latency.
    let code = match &response {
        Ok(r) => Some(r.status),
        Err(HttpError::Status { status, .. }) => Some(*status),
        _ => None,
    };
    let transport = match &response {
        Ok(r) if r.is_success() => Outcome::Success,
        Err(HttpError::Cancelled) => Outcome::Cancelled,
        Err(HttpError::TimedOut { .. }) => Outcome::Timeout,
        _ if matches!(code, Some(408 | 504)) => Outcome::Timeout,
        _ if matches!(code, Some(401 | 402 | 403 | 429)) => Outcome::Refused,
        _ => Outcome::Failure,
    };
    if let Some(span) = &mut observation {
        span.response(code, transport);
    }
    let status = match &response {
        Ok(response) => response.status.to_string(),
        Err(HttpError::Status { status, .. }) => status.to_string(),
        Err(HttpError::Cancelled) => "cancelled".to_owned(),
        Err(HttpError::TimedOut { .. }) => "timeout".to_owned(),
        Err(_) => "no_response".to_owned(),
    };
    let mut completion = Completion::default();
    let parsed = response.map_err(ApiError::Http).and_then(|response| {
        if !response.is_success() {
            return Err(status_error(&response));
        }
        let text = response.text().map_err(|err| ApiError::Decode {
            message: err.to_string(),
        })?;
        read_completion(text, &mut completion)
    });
    if let Some(span) = observation {
        let result = match (&parsed, completion.finish_reason.as_deref()) {
            (Err(_), _) if transport != Outcome::Success => transport,
            (Err(_), _) | (_, Some("error")) => Outcome::Failure,
            (_, Some("content_filter" | "refusal")) => Outcome::Refused,
            (Ok(false), _) => Outcome::Unknown,
            (Ok(true), _) => Outcome::Success,
        };
        span.finish(
            result,
            (!completion.model.is_empty()).then_some(completion.model.as_str()),
            completion
                .usage
                .as_ref()
                .map(|u| u.report(&completion.model)),
            !matches!(parsed, Ok(true)) || completion.finish_reason.as_deref() == Some("length"),
        );
    }
    let result = parsed.map(|_| completion);
    let usage = result
        .as_ref()
        .ok()
        .and_then(|completion| completion.usage.as_ref());
    let level = if result.is_ok() {
        LogLevel::Info
    } else {
        LogLevel::Warn
    };
    ctx.log().log(level, "usage", &format!(
        "openrouter.request model={} status={status} ms={} tokens_in={} tokens_out={} cost={} ok={} run_id={} step={}",
        diagnostic_id(&request.model), start.elapsed().as_millis(),
        usage.map_or_else(|| "-".into(), |u| u.prompt_tokens.to_string()),
        usage.map_or_else(|| "-".into(), |u| u.completion_tokens.to_string()),
        usage.and_then(Usage::total_cost).map_or_else(|| "-".into(), |cost| cost.to_string()),
        result.is_ok(), diagnostic_id(&step.run_id), diagnostic_id(&step.step_id)
    ));
    result
}

/// What OpenRouter says about `key`: its name, what it has used and what it may still spend.
pub(crate) fn key_info(
    ctx: &ModuleContext,
    key: &SecretString,
    cancel: &CancelToken,
) -> Result<KeyInfo, ApiError> {
    let http = authorized(HttpRequest::get(format!("{API_BASE_URL}/key")), key)
        .with_timeout_secs(KEY_TIMEOUT_SECS);
    let response = ctx.http().get(http, cancel).map_err(ApiError::Http)?;
    if !response.is_success() {
        return Err(status_error(&response));
    }
    let value: Value = response.json().map_err(|err| ApiError::Decode {
        message: err.to_string(),
    })?;
    let data = &value["data"];
    if !data.is_object() {
        return Err(ApiError::Decode {
            message: "it says nothing about the key".to_owned(),
        });
    }
    Ok(KeyInfo {
        label: data["label"]
            .as_str()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned),
        usage: data["usage"].as_f64(),
        limit: data["limit"].as_f64(),
        limit_remaining: data["limit_remaining"].as_f64(),
        is_free_tier: data["is_free_tier"].as_bool().unwrap_or(false),
    })
}

/// The error an answer with an error status carries.
fn status_error(response: &HttpResponse) -> ApiError {
    let message = response
        .json::<Value>()
        .ok()
        .and_then(|value| error_message(&value))
        .unwrap_or_else(|| {
            let text = response.text().unwrap_or_default().trim();
            if text.is_empty() || text.len() > 300 {
                format!("HTTP {}", response.status)
            } else {
                text.to_owned()
            }
        });
    ApiError::Status {
        status: response.status,
        message,
    }
}

/// The message of the `error` in an answer or one of a stream's events, with the provider that
/// raised it when OpenRouter says.
fn error_message(value: &Value) -> Option<String> {
    let error = value.get("error").filter(|error| !error.is_null())?;
    let message = error["message"]
        .as_str()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map_or_else(|| error.to_string(), str::to_owned);
    Some(match error["metadata"]["provider_name"].as_str() {
        Some(provider) if !message.contains(provider) => format!("{message} ({provider})"),
        _ => message,
    })
}

/// Reads a reply: a stream of server-sent events, as asked for, or a whole JSON answer.
#[cfg(test)]
pub(crate) fn parse_completion(text: &str) -> Result<Completion, ApiError> {
    let mut completion = Completion::default();
    read_completion(text, &mut completion)?;
    Ok(completion)
}

/// Keep the last known usage even if a later event is malformed. The return
/// value distinguishes a complete stream from one that ended mid-answer.
fn read_completion(text: &str, completion: &mut Completion) -> Result<bool, ApiError> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        let value: Value = serde_json::from_str(trimmed).map_err(|err| ApiError::Decode {
            message: err.to_string(),
        })?;
        apply_chunk(completion, &value)?;
        return Ok(true);
    }

    let mut data = String::new();
    let mut events = 0;
    let mut done = false;
    // A blank line ends an event; the extra one ends the last if the stream doesn't.
    for line in text.lines().chain(std::iter::once("")) {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if data.is_empty() {
                continue;
            }
            let event = std::mem::take(&mut data);
            if event.trim() == "[DONE]" {
                done = true;
                break;
            }
            events += 1;
            let value: Value = serde_json::from_str(&event).map_err(|err| ApiError::Decode {
                message: format!("an event isn't JSON: {err}"),
            })?;
            apply_chunk(completion, &value)?;
            continue;
        }
        // Comments (`: OPENROUTER PROCESSING`) keep the connection alive; other fields aren't
        // used.
        if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if events == 0 {
        return Err(ApiError::Decode {
            message: "it has no reply in it".to_owned(),
        });
    }
    Ok(done || completion.finish_reason.is_some())
}

/// Adds one event of a stream (or a whole answer) to `completion`: the first choice's text and
/// why it ended, the model, and the usage, which comes last.
fn apply_chunk(completion: &mut Completion, value: &Value) -> Result<(), ApiError> {
    if let Some(message) = error_message(value) {
        return Err(ApiError::Generation { message });
    }
    if let Some(model) = value["model"].as_str().filter(|model| !model.is_empty()) {
        model.clone_into(&mut completion.model);
    }
    for choice in value["choices"].as_array().into_iter().flatten() {
        if choice["index"].as_u64().unwrap_or(0) != 0 {
            continue;
        }
        if let Some(message) = error_message(choice) {
            return Err(ApiError::Generation { message });
        }
        for text in [&choice["delta"]["content"], &choice["message"]["content"]] {
            if let Some(text) = text.as_str() {
                completion.content.push_str(text);
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            completion.finish_reason = Some(reason.to_owned());
        }
    }
    if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
        completion.usage = Some(Usage::from_json(usage));
    }
    Ok(())
}
