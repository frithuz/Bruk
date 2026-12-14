//! The *Model call* step type (`step.type`, `bruk.openrouter/model_call`): one prompt to one
//! model, answered as text or JSON.

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, StepTypeId,
    services::SettingsScope,
    settings::{
        Field, FieldCondition, FieldKind, SelectChoice, SettingsMap, SettingsSchema,
        SettingsSection,
    },
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor, StepValueType,
        WorkflowStepHandler,
    },
};
use serde_json::{Value, json};

use crate::{
    DEFAULT_MODEL, STEP_TYPE_ID,
    api::{self, ChatRequest, Completion, ReplyFormat},
    check_model_id, inputs, key, notices, outputs,
    pane::dollars,
    setting_text, settings,
};

/// The *Model call* step type.
#[derive(Debug, Default)]
pub struct ModelCall;

impl ModelCall {
    pub fn new() -> Self {
        Self
    }
}

impl WorkflowStepHandler for ModelCall {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static(STEP_TYPE_ID), "Model call", "MC")
            .with_subtitle("One prompt to a model through OpenRouter")
            .with_input(
                StepPort::text(inputs::PROMPT, "Prompt")
                    .with_required(true)
                    .with_description("What the model is asked."),
            )
            .with_input(
                StepPort::text(inputs::SYSTEM, "System prompt")
                    .with_description("Instructions the model gets before the prompt."),
            )
            .with_input(
                StepPort::text(inputs::MODEL, "Model")
                    .with_description("An OpenRouter model id; the settings pane's by default."),
            )
            .with_input(
                StepPort::text(inputs::OUTPUT_FORMAT, "Reply as")
                    .with_description("`text`, or `json` for a reply that has to be JSON."),
            )
            .with_input(
                StepPort::new(inputs::JSON_SCHEMA, "JSON schema", StepValueType::Json)
                    .with_description("A JSON Schema a JSON reply has to match."),
            )
            .with_input(StepPort::new(
                inputs::TEMPERATURE,
                "Temperature",
                StepValueType::Number,
            ))
            .with_input(StepPort::new(
                inputs::MAX_TOKENS,
                "Max tokens",
                StepValueType::Integer,
            ))
            .with_input(
                StepPort::text(inputs::API_KEY, "API key")
                    .with_description("A key for this step only; the settings pane's by default."),
            )
            .with_output(StepPort::text(outputs::MODEL, "Model"))
            .with_output(StepPort::new(outputs::JSON, "JSON", StepValueType::Json))
            .with_output(StepPort::text(outputs::FINISH_REASON, "Finish reason"))
            .with_output(StepPort::new(
                outputs::PROMPT_TOKENS,
                "Prompt tokens",
                StepValueType::Integer,
            ))
            .with_output(StepPort::new(
                outputs::COMPLETION_TOKENS,
                "Completion tokens",
                StepValueType::Integer,
            ))
            .with_output(StepPort::new(
                outputs::COST,
                "Cost (USD)",
                StepValueType::Number,
            ))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(step_schema())
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        if cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let saved = ctx.settings().load(SettingsScope::Global)?;
        let call = chat_request(&request, &saved)?;

        let Some(reference) = request
            .text_input(inputs::API_KEY)
            .or_else(|| setting_text(&saved, settings::API_KEY))
        else {
            notices::no_key(ctx);
            return Err(ModuleError::invalid_input(
                "No OpenRouter key is picked. Pick yours under Settings › Modules › OpenRouter, or on the step.",
            ));
        };
        let key = match key::read_picked(ctx, reference) {
            Ok(key) => key,
            Err(err) => {
                if matches!(err, key::KeyError::Deleted) {
                    notices::key_deleted(ctx, reference);
                }
                return Err(err.into_module_error());
            }
        };

        log.info(&format!("Asking {} through OpenRouter", call.model));
        match api::complete(ctx, &key, &call, &request, log, cancel) {
            Ok(completion) => {
                notices::key_works(ctx, reference);
                Ok(outcome(&call, completion, log))
            }
            Err(err) if err.is_cancelled() || cancel.is_cancelled() => Err(ModuleError::Cancelled),
            Err(err) => {
                let message = err.describe();
                match err.status() {
                    Some(401) => notices::key_refused(ctx, reference, &message),
                    Some(402) => notices::credits_exhausted(ctx, reference, &message),
                    _ => {}
                }
                if err.is_refusal() {
                    log.error(&message);
                    Ok(StepExecOutcome::failed(message))
                } else {
                    Err(err.into_module_error())
                }
            }
        }
    }
}

/// The step inspector's form.
fn step_schema() -> SettingsSchema {
    let prompt = SettingsSection::new("prompt", "Prompt")
        .with_item(
            Field::new(
                inputs::PROMPT,
                "Prompt",
                FieldKind::Text {
                    placeholder: Some(
                        "Summarize this plan in three bullet points: {{ steps.plan.output }}"
                            .to_owned(),
                    ),
                    multiline: true,
                },
            )
            .with_required(true)
            .with_description(
                "What the model is asked. {{ }} expressions are filled in when the step runs.",
            ),
        )
        .with_item(
            Field::new(
                inputs::SYSTEM,
                "System prompt",
                FieldKind::Text {
                    placeholder: Some("You write short, plain release notes.".to_owned()),
                    multiline: true,
                },
            )
            .with_description("Instructions the model gets before the prompt."),
        );

    let model = SettingsSection::new("model", "Model")
        .with_item(
            Field::new(
                inputs::MODEL,
                "Model",
                FieldKind::Text {
                    placeholder: Some("The default from Settings › Modules › OpenRouter".to_owned()),
                    multiline: false,
                },
            )
            .with_description(format!(
                "An OpenRouter model id (`<provider>/<model>`), or empty for the settings pane's default ({DEFAULT_MODEL} unless changed there)."
            )),
        )
        .with_item(
            Field::new(
                inputs::TEMPERATURE,
                "Temperature",
                FieldKind::Number {
                    min: Some(0.0),
                    max: Some(2.0),
                },
            )
            .with_description("From 0 (focused) to 2 (varied); empty for the model's own."),
        )
        .with_item(
            Field::new(
                inputs::MAX_TOKENS,
                "Max tokens",
                FieldKind::integer(Some(1), None),
            )
            .with_description("The most tokens the reply may use; empty for the model's limit."),
        );

    let reply = SettingsSection::new("reply", "Reply")
        .with_item(
            Field::new(
                inputs::OUTPUT_FORMAT,
                "Reply as",
                FieldKind::choice([
                    SelectChoice::new(inputs::FORMAT_TEXT, "Text")
                        .with_description("The reply as the model writes it"),
                    SelectChoice::new(inputs::FORMAT_JSON, "JSON")
                        .with_description("The step fails unless the reply is JSON"),
                ]),
            )
            .with_default(json!(inputs::FORMAT_TEXT))
            .with_description(
                "The reply is the step's output. A JSON reply is also steps.<id>.json, compact.",
            ),
        )
        .with_item(
            Field::new(
                inputs::JSON_SCHEMA,
                "JSON schema",
                FieldKind::Json {
                    expect_array: false,
                },
            )
            .with_visible_when(FieldCondition::equals(
                inputs::OUTPUT_FORMAT,
                inputs::FORMAT_JSON,
            ))
            .with_description(
                "A JSON Schema the reply has to match, for models that support structured outputs. Empty for any JSON object.",
            ),
        );

    let key = SettingsSection::new("key", "API key").with_item(
        Field::new(
            inputs::API_KEY,
            "API key",
            FieldKind::SecretPicker {
                placeholder: Some("The key from Settings › Modules › OpenRouter".to_owned()),
            },
        )
        .with_description("Pick another of Bruk's secrets for this step only."),
    );

    SettingsSchema::new()
        .with_section(prompt)
        .with_section(model)
        .with_section(reply)
        .with_section(key)
}

/// The call a step asks for: its inputs, with the settings pane's model when it names none.
fn chat_request(
    request: &StepExecRequest,
    saved: &SettingsMap,
) -> Result<ChatRequest, ModuleError> {
    let prompt = request
        .text_input(inputs::PROMPT)
        .ok_or_else(|| ModuleError::invalid_input("The step has no prompt."))?;
    let model = request
        .text_input(inputs::MODEL)
        .or_else(|| setting_text(saved, settings::DEFAULT_MODEL))
        .unwrap_or(DEFAULT_MODEL);
    if let Err(problem) = check_model_id(model) {
        return Err(ModuleError::invalid_input(format!(
            "The model `{model}` {problem}."
        )));
    }
    let format = match request.text_input(inputs::OUTPUT_FORMAT) {
        None | Some(inputs::FORMAT_TEXT) => ReplyFormat::Text,
        Some(inputs::FORMAT_JSON) => json_format(request.inputs.get(inputs::JSON_SCHEMA))?,
        Some(other) => {
            return Err(ModuleError::invalid_input(format!(
                "`{other}` isn't a reply format: use `{}` or `{}`.",
                inputs::FORMAT_TEXT,
                inputs::FORMAT_JSON
            )));
        }
    };
    let max_tokens = match request.integer_input(inputs::MAX_TOKENS) {
        None => None,
        Some(tokens) if tokens >= 1 => Some(tokens as u64),
        Some(tokens) => {
            return Err(ModuleError::invalid_input(format!(
                "Max tokens has to be at least 1, not {tokens}."
            )));
        }
    };
    Ok(ChatRequest {
        model: model.to_owned(),
        system: request.text_input(inputs::SYSTEM).map(str::to_owned),
        prompt: prompt.to_owned(),
        temperature: request
            .inputs
            .get(inputs::TEMPERATURE)
            .and_then(Value::as_f64),
        max_tokens,
        format,
    })
}

/// A JSON reply's format: any JSON object, or one matching `schema` when the step gives one (as
/// JSON, or as text holding JSON, as YAML may write it).
fn json_format(schema: Option<&Value>) -> Result<ReplyFormat, ModuleError> {
    let schema = match schema {
        None | Some(Value::Null) => return Ok(ReplyFormat::Json),
        Some(Value::String(text)) if text.trim().is_empty() => return Ok(ReplyFormat::Json),
        Some(Value::String(text)) => serde_json::from_str(text).map_err(|err| {
            ModuleError::invalid_input(format!("The JSON schema isn't JSON: {err}"))
        })?,
        Some(value) => value.clone(),
    };
    match schema {
        Value::Object(map) if map.is_empty() => Ok(ReplyFormat::Json),
        Value::Object(_) => Ok(ReplyFormat::JsonSchema(schema)),
        _ => Err(ModuleError::invalid_input(
            "The JSON schema has to be a JSON object.",
        )),
    }
}

/// What the step gives the steps after it, from the model's reply.
fn outcome(call: &ChatRequest, completion: Completion, log: &dyn StepLogSink) -> StepExecOutcome {
    let model = if completion.model.is_empty() {
        call.model.clone()
    } else {
        completion.model
    };
    match &completion.usage {
        Some(usage) => log.info(&format!(
            "{model} answered: {} tokens in, {} out, {}",
            usage.prompt_tokens,
            usage.completion_tokens,
            usage
                .total_cost()
                .map_or_else(|| "cost not reported".to_owned(), dollars),
        )),
        None => log.warning("OpenRouter didn't say what the call used."),
    }
    match completion.finish_reason.as_deref() {
        Some("length") => {
            log.warning("The reply stopped at the token limit, so it may be cut short.")
        }
        Some("content_filter") => log.warning("The provider's content filter stopped the reply."),
        _ => {}
    }

    let content = completion.content.trim();
    let mut json_output = None;
    let mut outcome = if content.is_empty() {
        StepExecOutcome::failed(format!("{model} replied with nothing."))
    } else if call.format == ReplyFormat::Text {
        StepExecOutcome::succeeded(content)
    } else {
        match reply_json(content) {
            Ok((text, value)) => {
                json_output = Some(value.to_string());
                StepExecOutcome::succeeded(text)
            }
            Err(err) => {
                log.error(&format!("The reply isn't JSON: {err}"));
                StepExecOutcome::failed(format!("{model}'s reply isn't JSON: {err}"))
            }
        }
    };

    outcome = outcome.with_output(outputs::MODEL, model.clone());
    if let Some(json) = json_output {
        outcome = outcome.with_output(outputs::JSON, json);
    }
    if let Some(reason) = completion.finish_reason {
        outcome = outcome.with_output(outputs::FINISH_REASON, reason);
    }
    if let Some(usage) = completion.usage {
        outcome = outcome
            .with_output(outputs::PROMPT_TOKENS, usage.prompt_tokens.to_string())
            .with_output(
                outputs::COMPLETION_TOKENS,
                usage.completion_tokens.to_string(),
            );
        if let Some(cost) = usage.total_cost() {
            outcome = outcome.with_output(outputs::COST, decimal(cost));
        }
        outcome = outcome.with_usage(usage.report(&model));
    }
    outcome
}

/// A JSON reply's JSON, from inside a Markdown code fence when the model wrote one, and the text
/// it was read from.
fn reply_json(content: &str) -> Result<(&str, Value), String> {
    let text = strip_code_fence(content);
    serde_json::from_str(text)
        .map(|value| (text, value))
        .map_err(|err| err.to_string())
}

fn strip_code_fence(text: &str) -> &str {
    let Some(rest) = text.trim().strip_prefix("```") else {
        return text.trim();
    };
    // The fence's first line may name the language (```json).
    let body = match rest.split_once('\n') {
        Some((info, body)) if !info.contains(['{', '[']) => body,
        _ => rest,
    };
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

/// `amount` with up to six decimals and no trailing zeros (`0.000123`, `0.5`, `0`).
fn decimal(amount: f64) -> String {
    let text = format!("{amount:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}
