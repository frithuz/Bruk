//! The OpenRouter module against the test host: OpenRouter answered by the fake HTTP service,
//! the key picked from the fake secrets service.

use std::sync::Arc;

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleSettingsHandler,
    services::{ActionTarget, HttpError, HttpMethod, HttpRequest, SessionEnvToken, SettingsScope},
    settings::{
        FieldKind, NoticeTone, SettingActionOutcome, SettingsItem, SettingsMap, SettingsSchema,
    },
    steps::{StepExecOutcome, StepExecRequest, StepLogLevel, WorkflowStepHandler, step_type_uses},
    testing::{HttpFixture, RecordingStepLog, TestHost},
};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::{
    API_HOST, CREDITS_URL, DEFAULT_MODEL, KEYS_URL, MODULE_ID, OpenRouterModule, STEP_TYPE_ID,
    api::parse_completion, outputs, settings,
};

const KEY: &str = "sk-or-v1-test-0123456789abcdef";
const OTHER_KEY: &str = "sk-or-v1-other-fedcba9876543210";
const COMPLETIONS: &str = "https://openrouter.ai/api/v1/chat/completions";
const KEY_INFO: &str = "https://openrouter.ai/api/v1/key";
const MODEL: &str = "acme/swift-1";

struct Fixture {
    _temp: TempDir,
    host: TestHost,
    module: OpenRouterModule,
}

impl Fixture {
    /// The module with a key picked on its settings pane (`key-1`), and another among Bruk's
    /// secrets (`key-2`).
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let module = OpenRouterModule::new();
        let host = TestHost::for_module(&module, temp.path());
        host.secrets().insert_picked("key-1", KEY);
        host.secrets().insert_picked("key-2", OTHER_KEY);
        host.settings()
            .set_value(SettingsScope::Global, settings::API_KEY, "key-1");
        Self {
            _temp: temp,
            host,
            module,
        }
    }

    fn ctx(&self) -> ModuleContext {
        self.host.context()
    }

    fn step(&self) -> Arc<dyn WorkflowStepHandler> {
        self.host.step_handlers(&self.module).unwrap().remove(0)
    }

    fn pane(&self) -> Arc<dyn ModuleSettingsHandler> {
        self.module.settings_handler().unwrap()
    }

    fn pane_schema(&self) -> SettingsSchema {
        let schema = self.pane().settings_schema(&self.ctx()).unwrap();
        schema.validate().unwrap();
        schema
    }

    fn test_connection(&self, values: Value) -> Result<SettingActionOutcome, ModuleError> {
        self.pane()
            .invoke_setting_action(&self.ctx(), settings::TEST_CONNECTION, &map(values))
    }

    fn reply(&self, fixture: HttpFixture) {
        self.host
            .http()
            .respond_to(HttpMethod::Post, COMPLETIONS, fixture);
    }

    /// Runs a step whose `with:` is `with`, its inputs prepared as Bruk prepares them.
    fn run(&self, with: Value) -> (Result<StepExecOutcome, ModuleError>, RecordingStepLog) {
        self.run_with(with, &CancelToken::new())
    }

    fn run_with(
        &self,
        with: Value,
        cancel: &CancelToken,
    ) -> (Result<StepExecOutcome, ModuleError>, RecordingStepLog) {
        let step = self.step();
        let schema = step.settings_schema(&self.ctx()).unwrap();
        let inputs = step
            .descriptor()
            .prepare_inputs(&schema, &map(with))
            .unwrap();
        let request = StepExecRequest::new("ask", SessionEnvToken::new("session-1"))
            .with_run_id("run-1")
            .with_step_name("Ask a model")
            .with_project_name("api")
            .with_inputs(inputs);
        let log = RecordingStepLog::new();
        let outcome = step.execute(&self.ctx(), request, &log, cancel);
        (outcome, log)
    }

    /// The last request the module sent, and its body as JSON.
    fn sent(&self) -> (HttpRequest, Value) {
        let request = self
            .host
            .http()
            .requests()
            .pop()
            .expect("no request was sent");
        let body = request
            .body
            .as_deref()
            .map_or(Value::Null, |body| serde_json::from_slice(body).unwrap());
        (request, body)
    }

    fn active_notifications(&self) -> Vec<String> {
        self.host
            .notifications()
            .active()
            .into_iter()
            .map(|notification| notification.dedupe_key)
            .collect()
    }
}

fn map(value: Value) -> SettingsMap {
    serde_json::from_value(value).unwrap()
}

/// OpenRouter's answer to a streamed request: a keep-alive comment, then `events`, then the end.
fn stream(events: &[Value]) -> HttpFixture {
    let mut body = String::from(": OPENROUTER PROCESSING\n\n");
    for event in events {
        body.push_str(&format!("data: {event}\n\n"));
    }
    body.push_str("data: [DONE]\n\n");
    HttpFixture::ok(body).with_header("content-type", "text/event-stream")
}

fn text(content: &str) -> Value {
    json!({
        "id": "gen-1",
        "model": MODEL,
        "choices": [{ "index": 0, "delta": { "role": "assistant", "content": content }, "finish_reason": null }],
    })
}

fn finish(reason: &str) -> Value {
    json!({
        "id": "gen-1",
        "model": MODEL,
        "choices": [{ "index": 0, "delta": {}, "finish_reason": reason }],
    })
}

fn usage(prompt: u64, completion: u64, cost: Value) -> Value {
    json!({
        "id": "gen-1",
        "model": MODEL,
        "choices": [],
        "usage": {
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
            "cost": cost,
            "prompt_tokens_details": { "cached_tokens": 2 },
            "completion_tokens_details": { "reasoning_tokens": 1 },
        },
    })
}

fn answer(content: &str) -> HttpFixture {
    stream(&[text(content), finish("stop"), usage(12, 5, json!(0.000123))])
}

fn error_body(status: u16, message: &str) -> HttpFixture {
    HttpFixture::status(status)
        .with_body(json!({ "error": { "code": status, "message": message } }).to_string())
        .with_header("content-type", "application/json")
}

fn rows(schema: &SettingsSchema) -> Vec<String> {
    schema
        .items()
        .filter_map(|item| match item {
            SettingsItem::InfoRow(row) => Some(format!("{}: {}", row.label, row.value)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_module_loads_with_its_settings_pane_and_its_step_type() {
    let f = Fixture::new();
    f.host.load(&f.module).unwrap();
    let manifest = f.module.manifest();
    assert_eq!(manifest.id, MODULE_ID);
    assert_eq!(manifest.name, "OpenRouter");
    assert!(manifest.contributions.settings_pane);
    assert_eq!(manifest.contributions.step_types, [STEP_TYPE_ID]);
    assert_eq!(
        manifest.capabilities,
        [
            Capability::network([API_HOST]),
            Capability::Settings,
            Capability::Secrets,
            Capability::Notifications,
        ]
    );
    let descriptor = f.step().descriptor();
    assert_eq!(
        step_type_uses(&manifest.id, &descriptor.id),
        "bruk.openrouter/model_call"
    );
    assert_eq!(descriptor.title, "Model call");
    assert!(descriptor.input("prompt").unwrap().required);
    assert!(descriptor.output("cost").is_some());
}

#[test]
fn the_pane_picks_a_key_and_a_default_model() {
    let f = Fixture::new();
    let schema = f.pane_schema();
    assert!(matches!(
        schema.field(settings::API_KEY).unwrap().kind,
        FieldKind::SecretPicker { .. }
    ));
    assert_eq!(schema.defaults()[settings::DEFAULT_MODEL], DEFAULT_MODEL);
    assert!(schema.field(settings::SPEND_NOTES).is_some());
    let test = schema
        .items()
        .find(|item| item.id() == settings::TEST_CONNECTION)
        .unwrap();
    assert!(!SettingsSchema::is_visible(
        test,
        &schema.resolve(&SettingsMap::new())
    ));
    assert!(SettingsSchema::is_visible(
        test,
        &schema.resolve(&map(json!({ "api_key": "key-1" })))
    ));
    // Nothing is said about the key until Test Connection has asked.
    assert!(rows(&schema).is_empty());

    let problems = |model: &str| {
        f.pane()
            .validate_settings(&f.ctx(), &map(json!({ "default_model": model })))
            .unwrap()
    };
    for good in [DEFAULT_MODEL, "acme/swift-1:thinking", " acme/steady-2 "] {
        assert!(problems(good).is_empty(), "{good}");
    }
    for bad in ["swift-1", "acme /swift", "/swift", "acme/"] {
        let found = problems(bad);
        assert_eq!(found.len(), 1, "{bad}");
        assert_eq!(
            found[0].to_string(),
            "default_model has to be an OpenRouter model id (`<provider>/<model>`, such as openrouter/auto)"
        );
    }
}

#[test]
fn test_connection_shows_what_the_key_may_spend() {
    let f = Fixture::new();
    f.host.http().respond(
        KEY_INFO,
        HttpFixture::json(&json!({ "data": {
            "label": "Bruk on the laptop",
            "usage": 1.5,
            "limit": 10.0,
            "limit_remaining": 8.5,
            "is_free_tier": false,
        } })),
    );
    assert_eq!(
        f.test_connection(json!({ "api_key": "key-1" })).unwrap(),
        SettingActionOutcome::RefreshSchema
    );
    let (request, _) = f.sent();
    assert_eq!(request.method, HttpMethod::Get);
    assert_eq!(request.url, KEY_INFO);
    assert_eq!(request.headers["Authorization"], format!("Bearer {KEY}"));
    assert_eq!(
        rows(&f.pane_schema()),
        [
            "Key: Bruk on the laptop",
            "Used: $1.50",
            "Limit: $10.00 · $8.50 left"
        ]
    );

    // What was found about one key goes once another is picked.
    f.host
        .settings()
        .set_value(SettingsScope::Global, settings::API_KEY, "key-2");
    assert!(rows(&f.pane_schema()).is_empty());

    // A key with nothing left to spend, on an account that never bought credits, says so.
    f.host.http().respond(
        KEY_INFO,
        HttpFixture::json(&json!({ "data": {
            "label": null,
            "usage": 0.004,
            "limit": 1.0,
            "limit_remaining": 0.0,
            "is_free_tier": true,
        } })),
    );
    f.test_connection(json!({ "api_key": "key-2" })).unwrap();
    let schema = f.pane_schema();
    assert_eq!(
        rows(&schema),
        [
            "Key: Accepted (it has no name on OpenRouter)",
            "Used: $0.0040",
            "Limit: $1.00 · $0.00 left",
            "Account: Free tier: no credits bought yet, and paid models need them",
        ]
    );
    let warned: Vec<&str> = schema
        .items()
        .filter_map(|item| match item {
            SettingsItem::InfoRow(row) if row.tone == Some(NoticeTone::Warning) => {
                Some(row.id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(warned, ["key_limit", "key_tier"]);
}

#[test]
fn test_connection_says_what_is_wrong_with_the_key() {
    let f = Fixture::new();
    let err = f.test_connection(json!({})).unwrap_err();
    assert_eq!(err.to_string(), "Pick your OpenRouter key first.");

    let err = f.test_connection(json!({ "api_key": "gone" })).unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert!(
        err.to_string().contains("no longer in Settings › Secrets"),
        "{err}"
    );
    assert!(f.host.http().requests().is_empty());

    f.host
        .http()
        .respond(KEY_INFO, error_body(401, "No auth credentials found"));
    let err = f
        .test_connection(json!({ "api_key": "key-1" }))
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        err.to_string(),
        "OpenRouter didn't accept the API key: No auth credentials found"
    );
    assert!(rows(&f.pane_schema()).is_empty());
    // The pane shows the error; nothing waits in the Inbox for it.
    assert!(f.host.notifications().posted().is_empty());

    let err = f
        .pane()
        .invoke_setting_action(&f.ctx(), "launch", &SettingsMap::new())
        .unwrap_err();
    assert!(matches!(err, ModuleError::Unsupported { .. }));
}

#[test]
fn a_model_call_sends_the_prompt_and_reports_the_reply_its_tokens_and_cost() {
    let f = Fixture::new();
    f.reply(stream(&[
        text("Three "),
        text("bullets."),
        finish("stop"),
        usage(12, 5, json!(0.000123)),
    ]));
    let (outcome, log) = f.run(json!({
        "prompt": "Summarize the plan",
        "system": "Be brief",
        "temperature": 0.2,
        "max_tokens": 200,
    }));
    let outcome = outcome.unwrap();
    assert!(outcome.is_success());
    assert_eq!(outcome.summary, "Three bullets.");
    assert_eq!(outcome.outputs[outputs::MODEL], MODEL);
    assert_eq!(outcome.outputs[outputs::FINISH_REASON], "stop");
    assert_eq!(outcome.outputs[outputs::PROMPT_TOKENS], "12");
    assert_eq!(outcome.outputs[outputs::COMPLETION_TOKENS], "5");
    assert_eq!(outcome.outputs[outputs::COST], "0.000123");
    assert!(!outcome.outputs.contains_key(outputs::JSON));

    // Each token is counted once: the cached ones apart from the prompt's, the reasoning apart
    // from the reply's.
    let usage = outcome.usage.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.output_tokens,
            usage.reasoning_tokens
        ),
        (10, 2, 4, 1)
    );
    assert_eq!(usage.total_tokens(), 17);
    assert_eq!(usage.cost_micros, Some(123));
    assert!(!usage.cost_is_estimate);
    assert_eq!(usage.model.as_deref(), Some(MODEL));

    let (request, body) = f.sent();
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, COMPLETIONS);
    assert_eq!(request.headers["Authorization"], format!("Bearer {KEY}"));
    assert_eq!(request.headers["Content-Type"], "application/json");
    assert_eq!(request.headers["X-Title"], "Bruk");
    assert_eq!(request.timeout_secs, Some(600));
    assert_eq!(
        body,
        json!({
            "model": DEFAULT_MODEL,
            "messages": [
                { "role": "system", "content": "Be brief" },
                { "role": "user", "content": "Summarize the plan" },
            ],
            "stream": true,
            "temperature": 0.2,
            "max_tokens": 200,
        })
    );
    assert_eq!(
        log.messages(),
        [
            "Asking openrouter/auto through OpenRouter",
            "acme/swift-1 answered: 12 tokens in, 5 out, $0.0001",
        ]
    );
    // The key never shows in what the step reports.
    assert!(!format!("{:?}", log.entries()).contains(KEY));
}

#[test]
fn a_step_can_name_its_own_model_and_pick_its_own_key() {
    let f = Fixture::new();
    f.host.settings().set_value(
        SettingsScope::Global,
        settings::DEFAULT_MODEL,
        "acme/steady-2",
    );
    f.reply(answer("ok"));

    f.run(json!({ "prompt": "Hi" })).0.unwrap();
    let (request, body) = f.sent();
    assert_eq!(body["model"], "acme/steady-2");
    assert_eq!(request.headers["Authorization"], format!("Bearer {KEY}"));
    assert!(body.get("temperature").is_none());
    assert!(body.get("max_tokens").is_none());
    assert_eq!(
        body["messages"],
        json!([{ "role": "user", "content": "Hi" }])
    );

    f.run(json!({ "prompt": "Hi", "model": MODEL, "api_key": "key-2" }))
        .0
        .unwrap();
    let (request, body) = f.sent();
    assert_eq!(body["model"], MODEL);
    assert_eq!(
        request.headers["Authorization"],
        format!("Bearer {OTHER_KEY}")
    );

    let sent = f.host.http().requests().len();
    let err = f
        .run(json!({ "prompt": "Hi", "model": "swift-1" }))
        .0
        .unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        err.to_string(),
        "The model `swift-1` has to be an OpenRouter model id (`<provider>/<model>`, such as openrouter/auto)."
    );
    assert_eq!(f.host.http().requests().len(), sent);
}

#[test]
fn a_json_reply_is_checked_and_given_as_json() {
    let f = Fixture::new();
    let schema = json!({
        "type": "object",
        "properties": { "title": { "type": "string" } },
        "required": ["title"],
    });
    f.reply(answer(
        "```json\n{\"title\": \"Fix login\",\n \"labels\": [\"bug\"]}\n```",
    ));
    let (outcome, _) = f.run(json!({
        "prompt": "Triage the issue",
        "output_format": "json",
        "json_schema": schema,
    }));
    let outcome = outcome.unwrap();
    assert!(outcome.is_success());
    assert_eq!(
        outcome.summary,
        "{\"title\": \"Fix login\",\n \"labels\": [\"bug\"]}"
    );
    let json: Value = serde_json::from_str(&outcome.outputs[outputs::JSON]).unwrap();
    assert_eq!(json, json!({ "title": "Fix login", "labels": ["bug"] }));
    assert!(!outcome.outputs[outputs::JSON].contains('\n'));
    let (_, body) = f.sent();
    assert_eq!(
        body["response_format"],
        json!({
            "type": "json_schema",
            "json_schema": { "name": "reply", "strict": true, "schema": schema },
        })
    );
    // Only providers that honour the format answer.
    assert_eq!(body["provider"], json!({ "require_parameters": true }));

    // Without a schema, any JSON object will do; a schema written as text is read as JSON.
    f.run(json!({ "prompt": "Triage", "output_format": "json" }))
        .0
        .unwrap();
    assert_eq!(
        f.sent().1["response_format"],
        json!({ "type": "json_object" })
    );
    f.run(json!({
        "prompt": "Triage",
        "output_format": "json",
        "json_schema": "{\"type\": \"object\"}",
    }))
    .0
    .unwrap();
    assert_eq!(
        f.sent().1["response_format"]["json_schema"]["schema"],
        json!({ "type": "object" })
    );
    let err = f
        .run(json!({ "prompt": "Triage", "output_format": "json", "json_schema": [1] }))
        .0
        .unwrap_err();
    assert_eq!(err.to_string(), "The JSON schema has to be a JSON object.");

    // A reply that isn't JSON fails the step, for a loop to try again.
    f.reply(answer("Sure! Here's the triage: it's a bug."));
    let (outcome, log) = f.run(json!({ "prompt": "Triage", "output_format": "json" }));
    let outcome = outcome.unwrap();
    assert!(!outcome.is_success());
    assert!(
        outcome
            .summary
            .starts_with("acme/swift-1's reply isn't JSON: "),
        "{}",
        outcome.summary
    );
    assert!(!outcome.outputs.contains_key(outputs::JSON));
    // What it used still counts.
    assert_eq!(outcome.usage.unwrap().cost_micros, Some(123));
    assert_eq!(log.at(StepLogLevel::Error).len(), 1);
}

#[test]
fn replies_read_whole_or_streamed_and_costs_with_your_own_provider_key() {
    let f = Fixture::new();
    // A whole answer, as OpenRouter gives one when it doesn't stream.
    f.reply(HttpFixture::json(&json!({
        "id": "gen-2",
        "model": MODEL,
        "choices": [{ "index": 0, "message": { "role": "assistant", "content": "Hi" }, "finish_reason": "stop" }],
        "usage": {
            "prompt_tokens": 3,
            "completion_tokens": 1,
            "cost": 0.0001,
            "is_byok": true,
            "cost_details": { "upstream_inference_cost": 0.002 },
        },
    })));
    let outcome = f.run(json!({ "prompt": "Hi" })).0.unwrap();
    assert_eq!(outcome.summary, "Hi");
    // With the account's own provider key, the provider's charge counts too.
    assert_eq!(outcome.usage.as_ref().unwrap().cost_micros, Some(2_100));
    assert_eq!(outcome.outputs[outputs::COST], "0.0021");

    // OpenRouter didn't say what the call cost: its tokens count, with no cost.
    f.reply(stream(&[
        text("Hi"),
        finish("length"),
        usage(3, 1, Value::Null),
    ]));
    let (outcome, log) = f.run(json!({ "prompt": "Hi" }));
    let outcome = outcome.unwrap();
    assert_eq!(outcome.usage.as_ref().unwrap().cost_micros, None);
    assert!(!outcome.outputs.contains_key(outputs::COST));
    assert_eq!(outcome.outputs[outputs::FINISH_REASON], "length");
    assert_eq!(
        log.messages()[1],
        "acme/swift-1 answered: 3 tokens in, 1 out, cost not reported"
    );
    assert_eq!(
        log.at(StepLogLevel::Warning),
        ["The reply stopped at the token limit, so it may be cut short."]
    );

    // An empty reply did nothing for the steps after it.
    f.reply(stream(&[finish("content_filter")]));
    let (outcome, log) = f.run(json!({ "prompt": "Hi" }));
    let outcome = outcome.unwrap();
    assert!(!outcome.is_success());
    assert_eq!(outcome.summary, "acme/swift-1 replied with nothing.");
    assert!(outcome.usage.is_none());
    assert_eq!(
        log.at(StepLogLevel::Warning),
        [
            "OpenRouter didn't say what the call used.",
            "The provider's content filter stopped the reply."
        ]
    );
}

#[test]
fn streams_are_read_event_by_event() {
    let crlf = "data: {\"model\":\"acme/swift-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\r\n\r\n: keep-alive\r\n\r\nevent: message\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"b\"},\"finish_reason\":\"stop\"}]}\r\n";
    let completion = parse_completion(crlf).unwrap();
    assert_eq!(completion.content, "ab");
    assert_eq!(completion.model, MODEL);
    assert_eq!(completion.finish_reason.as_deref(), Some("stop"));

    // An event's data may span lines; other choices are left out.
    let split = "data: {\"choices\":[{\"index\":1,\"delta\":{\"content\":\"x\"}},\ndata: {\"index\":0,\"delta\":{\"content\":\"y\"}}]}\n\ndata: [DONE]\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"late\"}}]}\n\n";
    assert_eq!(parse_completion(split).unwrap().content, "y");

    for broken in ["", ": only a comment\n\n", "data: [DONE]\n\n"] {
        assert!(parse_completion(broken).is_err(), "{broken:?}");
    }
    assert!(parse_completion("data: {not json}\n\n").is_err());
}

#[test]
fn model_call_diagnostics_keep_the_status_but_no_credentials_prompt_or_response() {
    let f = Fixture::new();
    for status in [401, 402, 429] {
        f.reply(error_body(status, "private response"));
        let _ = f.run(json!({ "prompt": "private prompt", "model": MODEL }));
        assert!(
            f.host
                .log()
                .contains(&format!("openrouter.request model={MODEL} status={status}"))
        );
    }
    let lines = f.host.log().messages();
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("openrouter.request"))
            .count(),
        3
    );
    for line in lines {
        assert!(!line.contains(KEY) && !line.contains("private"));
    }
}

#[test]
fn openrouter_refusing_a_call_fails_the_step_and_what_people_must_fix_reaches_the_inbox() {
    let f = Fixture::new();

    // A key OpenRouter doesn't take: the step can't run, and Inbox › Setup says so.
    f.reply(error_body(401, "User not found."));
    let err = f.run(json!({ "prompt": "Hi" })).0.unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        err.to_string(),
        "OpenRouter didn't accept the API key: User not found."
    );
    let refused = f.host.notifications().get("key-refused:key-1").unwrap();
    assert!(refused.surface_in_inbox_setup);
    assert_eq!(refused.tone, NoticeTone::Warning);
    assert_eq!(
        refused.action.unwrap().target,
        ActionTarget::OpenUrl {
            url: KEYS_URL.to_owned()
        }
    );

    // Out of credits: the step ran and failed, for a loop to try again once there are some.
    f.reply(error_body(402, "Insufficient credits"));
    let (outcome, log) = f.run(json!({ "prompt": "Hi" }));
    let outcome = outcome.unwrap();
    assert!(!outcome.is_success());
    assert_eq!(
        outcome.summary,
        "The OpenRouter account or key is out of credits: Insufficient credits"
    );
    assert_eq!(
        log.at(StepLogLevel::Error),
        std::slice::from_ref(&outcome.summary)
    );
    let credits = f.host.notifications().get("out-of-credits:key-1").unwrap();
    assert_eq!(
        credits.action.unwrap().target,
        ActionTarget::OpenUrl {
            url: CREDITS_URL.to_owned()
        }
    );

    f.reply(error_body(429, "Rate limit exceeded"));
    let outcome = f.run(json!({ "prompt": "Hi" })).0.unwrap();
    assert_eq!(
        outcome.summary,
        "OpenRouter is rate limiting this key: Rate limit exceeded"
    );
    f.reply(error_body(503, "No allowed providers are available"));
    assert!(!f.run(json!({ "prompt": "Hi" })).0.unwrap().is_success());

    // A request OpenRouter can't use is the step's input.
    f.reply(error_body(400, "acme/nope is not a valid model ID"));
    let err = f.run(json!({ "prompt": "Hi" })).0.unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        err.to_string(),
        "OpenRouter couldn't use the request: acme/nope is not a valid model ID"
    );

    // The model failing as it writes, after OpenRouter answered.
    f.reply(stream(&[
        text("Part"),
        json!({
            "error": { "code": 502, "message": "Provider disconnected", "metadata": { "provider_name": "Acme" } },
            "choices": [{ "index": 0, "delta": { "content": "" }, "finish_reason": "error" }],
        }),
    ]));
    let outcome = f.run(json!({ "prompt": "Hi" })).0.unwrap();
    assert!(!outcome.is_success());
    assert_eq!(
        outcome.summary,
        "The model failed while it wrote its reply: Provider disconnected (Acme)"
    );

    assert_eq!(
        f.active_notifications(),
        ["key-refused:key-1", "out-of-credits:key-1"]
    );
    // A call that works shows the key works, and its items go.
    f.reply(answer("ok"));
    f.run(json!({ "prompt": "Hi" })).0.unwrap();
    assert!(f.active_notifications().is_empty());
}

#[test]
fn without_a_key_it_can_use_the_step_says_where_to_pick_one() {
    let f = Fixture::new();
    f.host
        .settings()
        .set(SettingsScope::Global, SettingsMap::new());
    let err = f.run(json!({ "prompt": "Hi" })).0.unwrap_err();
    assert!(matches!(err, ModuleError::InvalidInput { .. }));
    assert_eq!(
        err.to_string(),
        "No OpenRouter key is picked. Pick yours under Settings › Modules › OpenRouter, or on the step."
    );
    assert_eq!(f.active_notifications(), ["no-key"]);

    let err = f
        .run(json!({ "prompt": "Hi", "api_key": "gone" }))
        .0
        .unwrap_err();
    assert!(
        err.to_string().contains("no longer in Settings › Secrets"),
        "{err}"
    );
    assert_eq!(f.active_notifications(), ["key-deleted:gone", "no-key"]);

    f.host.secrets().insert_picked("blank", "  \n");
    let err = f
        .run(json!({ "prompt": "Hi", "api_key": "blank" }))
        .0
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "The OpenRouter key that was picked is empty. Replace it in Settings › Secrets."
    );
    assert!(f.host.http().requests().is_empty());

    // A key picked on the step is enough, and it clears the item about having none.
    f.reply(answer("ok"));
    f.run(json!({ "prompt": "Hi", "api_key": "key-2" }))
        .0
        .unwrap();
    assert_eq!(f.active_notifications(), ["key-deleted:gone"]);
}

#[test]
fn picking_a_key_on_the_pane_clears_the_item_about_having_none() {
    let f = Fixture::new();
    f.host
        .settings()
        .set(SettingsScope::Global, SettingsMap::new());
    f.run(json!({ "prompt": "Hi" })).0.unwrap_err();
    assert_eq!(f.active_notifications(), ["no-key"]);

    // Saved without a key, or not saved at all, it stays.
    let problems = |values: Value| f.pane().validate_settings(&f.ctx(), &map(values)).unwrap();
    assert!(problems(json!({ "default_model": DEFAULT_MODEL })).is_empty());
    assert_eq!(f.active_notifications(), ["no-key"]);
    assert_eq!(
        problems(json!({ "api_key": "key-1", "default_model": "swift-1" })).len(),
        1
    );
    assert_eq!(f.active_notifications(), ["no-key"]);

    // Saved with a key picked, it goes.
    assert!(problems(json!({ "api_key": "key-1", "default_model": DEFAULT_MODEL })).is_empty());
    assert!(f.active_notifications().is_empty());
}

#[test]
fn stop_ends_the_call_and_no_answer_means_the_step_could_not_run() {
    let f = Fixture::new();
    f.reply(answer("ok"));
    let stopped = CancelToken::new();
    stopped.cancel();
    let err = f
        .run_with(json!({ "prompt": "Hi" }), &stopped)
        .0
        .unwrap_err();
    assert!(err.is_cancelled());
    assert!(f.host.http().requests().is_empty());

    f.host.http().fail(COMPLETIONS, HttpError::Cancelled);
    assert!(
        f.run(json!({ "prompt": "Hi" }))
            .0
            .unwrap_err()
            .is_cancelled()
    );

    f.host.http().fail(
        COMPLETIONS,
        HttpError::Network {
            url: COMPLETIONS.to_owned(),
            message: "dns error".to_owned(),
        },
    );
    let err = f.run(json!({ "prompt": "Hi" })).0.unwrap_err();
    assert_eq!(err.to_string(), "Couldn't reach OpenRouter: dns error");

    // Too slow is the model's doing: worth another try.
    f.host.http().fail(
        COMPLETIONS,
        HttpError::TimedOut {
            url: COMPLETIONS.to_owned(),
        },
    );
    let outcome = f.run(json!({ "prompt": "Hi" })).0.unwrap();
    assert!(!outcome.is_success());
    assert_eq!(outcome.summary, "OpenRouter didn't answer in time.");
}
