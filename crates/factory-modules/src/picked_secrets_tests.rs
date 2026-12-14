//! Picker choices through real built-in modules. Only the secret store and HTTP are fakes.

use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleError, ModuleId,
    issues::IssueProject,
    services::{HttpError, HttpMethod, SettingsScope},
    settings::SettingsMap,
};
use factory_module_github as github;
use factory_module_itsaplan as plan;
use factory_module_openrouter as router;
use factory_secrets::{MemoryStore, SecretStore};
use serde_json::{Value, json};

use crate::{
    HostError, ModuleHost, ModuleHostConfig, PickedSecrets, StepRunRequest,
    http::{HttpTransport, TransportResponse},
    lock,
};

#[derive(Default)]
struct Fakes {
    store: MemoryStore,
    reads: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
    traces: Mutex<Vec<Value>>,
    direct: Mutex<Vec<Value>>,
}

impl Fakes {
    fn put(&self, id: &str, value: &str) {
        self.store.set(id, id, &value.to_owned().into()).unwrap();
    }

    fn check(&self, reads: &[&str], credentials: &[&str]) {
        assert_eq!(*lock(&self.reads), reads);
        assert_eq!(*lock(&self.sent), credentials);
    }
}

impl PickedSecrets for Fakes {
    fn resolve(&self, id: &str) -> Result<Option<secrecy::SecretString>, String> {
        lock(&self.reads).push(id.to_owned());
        self.store.get(id).map_err(|err| err.to_string())
    }
}

impl HttpTransport for Fakes {
    fn send(
        &self,
        _method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        request_body: Option<&[u8]>,
        _timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        let (header, body) = match url.split('?').next().unwrap() {
            "https://api.github.com/repos/acme/api/issues" => ("authorization", json!([])),
            "https://plan.example.com/api/me" => ("x-api-key", json!({"authenticated": true})),
            "https://plan.example.com/api/projects" => ("x-api-key", json!([])),
            "http://127.0.0.1:4318/v1/traces" => {
                assert!(
                    headers
                        .keys()
                        .all(|k| !k.to_ascii_lowercase().contains("langfuse")
                            && !k.eq_ignore_ascii_case("authorization"))
                );
                lock(&self.direct).push(serde_json::from_slice(request_body.unwrap()).unwrap());
                return Ok(TransportResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Box::new(Cursor::new("{}")),
                });
            }
            "https://us.cloud.langfuse.com/api/public/projects" => {
                assert_eq!(_method, HttpMethod::Get);
                assert!(request_body.is_none());
                ("authorization", json!({"data":[{"id":"test-project"}]}))
            }
            "https://us.cloud.langfuse.com/api/public/otel/v1/traces" => {
                assert_eq!(_method, HttpMethod::Post);
                assert!(
                    headers
                        .iter()
                        .any(|(k, v)| k.eq_ignore_ascii_case("langfuse-project-id")
                            && v == "test-project")
                );
                assert!(headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("x-langfuse-ingestion-version") && v == "4"
                }));
                let body: Value = serde_json::from_slice(request_body.unwrap()).unwrap();
                lock(&self.traces).push(body);
                ("authorization", json!({}))
            }
            "https://openrouter.ai/api/v1/key" => ("authorization", json!({"data": {}})),
            "https://openrouter.ai/api/v1/chat/completions" => (
                "authorization",
                json!({"choices": [{"message": {"content": "Hello"}, "finish_reason": "stop"}]}),
            ),
            _ => panic!("unexpected request"),
        };
        let (_, credential) = headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(header))
            .unwrap();
        lock(&self.sent).push(credential.clone());
        let (status, body) = if url.ends_with("/chat/completions") {
            let request: Value = serde_json::from_slice(request_body.unwrap()).unwrap();
            let usage = json!({"usage":{"prompt_tokens":12, "completion_tokens":5, "cost":0.000123,
                "prompt_tokens_details":{"cached_tokens":2},"completion_tokens_details":{"reasoning_tokens":1}}});
            let chunk =
                json!({"model":"acme/served","choices":[{"delta":{"content":"private answer"}}]});
            match request["model"].as_str().unwrap() {
                "acme/stream" => (
                    200,
                    format!("data: {chunk}\n\ndata: {usage}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
                ),
                "acme/json" => (
                    200,
                    json!({"choices":[{"message":{"content":"Hi"},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":4,"completion_tokens":2}})
                    .to_string(),
                ),
                "acme/partial" => (
                    200,
                    format!("data: {chunk}\n\ndata: {usage}\n\ndata: broken\n\n"),
                ),
                "acme/refused" => (
                    403,
                    json!({"error":{"message":"private reason"}}).to_string(),
                ),
                "acme/cancelled" => return Err(HttpError::Cancelled),
                "acme/timeout" => {
                    return Err(HttpError::TimedOut {
                        url: url.to_owned(),
                    });
                }
                _ => (200, body.to_string()),
            }
        } else {
            (200, body.to_string())
        };
        Ok(TransportResponse {
            status,
            headers: BTreeMap::new(),
            body: Box::new(Cursor::new(body)),
        })
    }
}

fn fixture() -> (tempfile::TempDir, ModuleHost, Arc<Fakes>) {
    let home = tempfile::tempdir().unwrap();
    let fakes = Arc::new(Fakes::default());
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_picked_secrets(fakes.clone())
            .with_transport(fakes.clone()),
        vec![
            Arc::new(github::GitHubModule::new()),
            Arc::new(plan::ItsAPlanModule::new()),
            Arc::new(router::OpenRouterModule::new()),
            #[cfg(feature = "langfuse")]
            Arc::new(factory_module_langfuse::Langfuse),
        ],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    (home, host, fakes)
}

fn map(value: Value) -> SettingsMap {
    serde_json::from_value(value).unwrap()
}

fn denied<T>(result: Result<T, HostError>) {
    assert!(matches!(
        result,
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
}

#[test]
fn github_sync_uses_the_projects_pick_until_the_token_is_deleted() {
    let (_home, host, fakes) = fixture();
    fakes.put("token-1", "github-token-a");
    let values = map(json!({
        "repository": "acme/api", "sign_in": "personal_token", "token": "token-1",
        "completed_days": 0
    }));
    for id in [1, 2] {
        assert!(
            host.seed_issue_source_settings(github::SOURCE_ID, id, &values)
                .unwrap()
        );
    }
    let sync = |id| {
        host.list_issues(
            github::SOURCE_ID,
            &IssueProject::new(id, "api", "/src/api"),
            &[],
            &CancelToken::new(),
        )
    };
    denied(sync(1));
    host.set_picked_secret(
        &ModuleId::from_static(github::MODULE_ID),
        SettingsScope::Project(1),
        "issues/github/token",
        Some("token-1"),
    )
    .unwrap();
    denied(sync(2));
    fakes.check(&[], &[]);

    sync(1).unwrap();
    fakes.put("token-1", "github-token-b");
    sync(1).unwrap();
    fakes.store.delete("token-1").unwrap();
    assert!(sync(1).unwrap_err().to_string().contains("no longer"));
    // Recreating the same ID after deletion must not revive a stale selection.
    fakes.put("token-1", "github-token-c");
    denied(sync(1));
    fakes.check(
        &["token-1"; 3],
        &["Bearer github-token-a", "Bearer github-token-b"],
    );
}

#[test]
fn its_a_plan_reads_the_pane_key_and_project_override_in_their_own_contexts() {
    let (_home, host, fakes) = fixture();
    let id = ModuleId::from_static(plan::MODULE_ID);
    let project = IssueProject::new(1, "api", "/src/api");
    let values = |key| map(json!({"server": "https://plan.example.com", "api_key": key}));
    let test = |key| {
        host.invoke_module_setting_action(
            plan::MODULE_ID,
            plan::settings::TEST_CONNECTION,
            &values(key),
        )
    };
    fakes.put("default", "plan-default-key");
    fakes.put("override", "plan-project-key");
    host.save_module_settings(plan::MODULE_ID, &values("default"))
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Global,
        "settings/api_key",
        Some("default"),
    )
    .unwrap();
    test("default").unwrap();
    host.issue_source_settings_schema(plan::SOURCE_ID, &project)
        .unwrap();

    host.save_issue_source_settings(plan::SOURCE_ID, &project, &values("override"))
        .unwrap();
    host.set_picked_secret(
        &id,
        SettingsScope::Project(1),
        "issues/itsaplan/api_key",
        Some("override"),
    )
    .unwrap();
    host.issue_source_settings_schema(plan::SOURCE_ID, &project)
        .unwrap();
    denied(test("override"));
    fakes.check(
        &["default", "default", "override"],
        &["plan-default-key", "plan-default-key", "plan-project-key"],
    );
}

#[test]
fn openrouter_workflow_inputs_cannot_choose_an_unapproved_key() {
    let (home, host, fakes) = fixture();
    let id = ModuleId::from_static(router::MODULE_ID);
    fakes.put("pane", "openrouter-default");
    fakes.put("step", "openrouter-step");
    let values = map(json!({"api_key": "pane", "default_model": router::DEFAULT_MODEL}));
    host.save_module_settings(router::MODULE_ID, &values)
        .unwrap();
    host.set_picked_secret(&id, SettingsScope::Global, "settings/api_key", Some("pane"))
        .unwrap();
    host.invoke_module_setting_action(
        router::MODULE_ID,
        router::settings::TEST_CONNECTION,
        &values,
    )
    .unwrap();

    let run = |project, key: Option<&str>| {
        let mut inputs = map(json!({"prompt": "Greet me"}));
        if let Some(key) = key {
            inputs.insert("api_key".into(), json!(key));
        }
        host.run_step(
            "bruk.openrouter/model_call",
            StepRunRequest::new("ask", home.path())
                .with_project(project, "api")
                .with_inputs(inputs),
            &|_| {},
            &CancelToken::new(),
        )
    };
    assert_eq!(run(Some(1), None).unwrap().summary, "Hello");
    host.set_picked_secret(
        &ModuleId::from_static(plan::MODULE_ID),
        SettingsScope::Project(1),
        "issues/itsaplan/api_key",
        Some("step"),
    )
    .unwrap();
    denied(run(Some(1), Some("step")));
    let scope = SettingsScope::Project(1);
    let slot = "workflow/chat/ask/api_key";
    host.set_picked_secret(&id, scope, slot, Some("step"))
        .unwrap();
    denied(run(None, Some("step")));
    denied(run(Some(2), Some("step")));
    assert_eq!(run(Some(1), Some("step")).unwrap().summary, "Hello");
    host.set_picked_secret(&id, scope, slot, None).unwrap();
    denied(run(Some(1), Some("step")));
    fakes.check(
        &["pane", "pane", "step"],
        &[
            "Bearer openrouter-default",
            "Bearer openrouter-default",
            "Bearer openrouter-step",
        ],
    );
}

#[test]
fn openrouter_records_only_completion_requests_under_their_own_step_attempts() {
    use crate::telemetry::{Operation as Op, Outcome as End};
    let (home, host, fakes) = fixture();
    fakes.put("pane", "private-token");
    let id = ModuleId::from_static(router::MODULE_ID);
    let values = map(json!({"api_key": "pane", "default_model": router::DEFAULT_MODEL}));
    host.save_module_settings(router::MODULE_ID, &values)
        .unwrap();
    host.set_picked_secret(&id, SettingsScope::Global, "settings/api_key", Some("pane"))
        .unwrap();
    let sink = host.telemetry.record("test");
    host.invoke_module_setting_action(
        router::MODULE_ID,
        router::settings::TEST_CONNECTION,
        &values,
    )
    .unwrap();
    assert!(sink.spans().is_empty());

    let run = host.telemetry.start(Op::Run);
    let call = |model: &str, format: &str| {
        let parent = run.child(Op::Module);
        let request = StepRunRequest::new("ask", home.path())
            .with_telemetry(parent.context())
            .with_inputs(map(
                json!({"model":model, "prompt":"private prompt", "output_format":format}),
            ));
        let outcome = host.run_step(
            "bruk.openrouter/model_call",
            request,
            &|_| {},
            &CancelToken::new(),
        );
        let id = parent.context().context.span_id;
        parent.finish(if outcome.as_ref().is_ok_and(|o| o.is_success()) {
            End::Success
        } else {
            End::Failure
        });
        (id, outcome)
    };
    let ((stream, outcome), (plain, json)) = std::thread::scope(|scope| {
        let handle = scope.spawn(|| call("acme/stream", "json"));
        let plain = call("acme/json", "text");
        (handle.join().unwrap(), plain)
    });
    let invalid = outcome.unwrap();
    assert!(!invalid.is_success()); // The completed generation wasn't valid JSON.
    assert_eq!(invalid.usage.unwrap().cost_micros, Some(123));
    assert_eq!(json.unwrap().summary, "Hi");
    let partial = call("acme/partial", "text").0;
    let refused = call("acme/refused", "text").0;
    let timeout = call("acme/timeout", "text").0;
    let cancelled = call("acme/cancelled", "text").0;
    run.finish(End::Success);
    let spans = sink.spans();
    let generations = spans
        .iter()
        .filter(|s| s.operation == Op::ModelRequest)
        .collect::<Vec<_>>();
    assert_eq!(generations.len(), 6);
    let generation = |parent: &str| {
        *generations
            .iter()
            .find(|s| s.parent_id.as_deref() == Some(parent))
            .unwrap()
    };
    let streamed = generation(&stream);
    assert_eq!(streamed.outcome, End::Success);
    assert_eq!(
        streamed.fields.requested_model,
        Some(host.telemetry.opaque("model", "acme/stream"))
    );
    assert_eq!(
        streamed.fields.reported_model,
        Some(host.telemetry.opaque("model", "acme/served"))
    );
    let usage = streamed.fields.usage.as_ref().unwrap();
    assert_eq!((usage.total_tokens(), usage.cost_micros), (17, Some(123)));
    assert_eq!(generation(&plain).fields.reported_model, None);
    assert_eq!(
        generation(&plain)
            .fields
            .usage
            .as_ref()
            .unwrap()
            .cost_micros,
        None
    );
    assert!(generation(&partial).fields.incomplete);
    assert_eq!(generation(&partial).outcome, End::Failure);
    assert_eq!(generation(&refused).fields.http_status, Some(403));
    assert_eq!(generation(&refused).outcome, End::Refused);
    assert_eq!(generation(&timeout).outcome, End::Timeout);
    assert_eq!(generation(&cancelled).outcome, End::Cancelled);
    for request in generations {
        let http = spans
            .iter()
            .find(|s| s.parent_id.as_ref() == Some(&request.context.span_id))
            .unwrap();
        assert_eq!(http.operation, Op::HttpAttempt);
        assert!(http.fields.usage.is_none());
        assert!(http.start_ns >= request.start_ns && http.end_ns <= request.end_ns);
    }
    assert!(!serde_json::to_string(&spans).unwrap().contains("private"));
}

#[cfg(feature = "langfuse")]
#[test]
fn langfuse_only_uses_the_selected_key_and_live_project_grant() {
    use crate::telemetry::{Capture, Grant, Operation, Outcome};
    use factory_module_langfuse::MODULE_ID as ID;
    let (_home, host, fakes) = fixture();
    let id = ModuleId::from_static(ID);
    let t = &host.telemetry;
    let full = Capture {
        prompts: true,
        ..Default::default()
    };
    t.set_capture(full);
    let other = t.record("independent");
    host.direct_otlp(
        "http://127.0.0.1:4318/v1/traces",
        "",
        Grant {
            traces: true,
            capture: full,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    fakes.put("selected", "sk-lf-original");
    assert!(host.exporter_offer(ID).unwrap().is_none());
    t.start(Operation::Chat).finish(Outcome::Success);
    host.set_module_enabled(ID, true).unwrap();
    let values = map(
        json!({"region":"us","project":"test-project","environment":"test","api_key":"selected"}),
    );
    host.save_module_settings(ID, &values).unwrap();
    denied(host.invoke_module_setting_action(ID, "test", &values));
    host.set_picked_secret(
        &id,
        SettingsScope::Global,
        "settings/api_key",
        Some("selected"),
    )
    .unwrap();
    let offer = host.exporter_offer(ID).unwrap().unwrap();
    let mut grant = Grant {
        traces: true,
        capture: Capture {
            chats: false,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(
        host.approve_exporter(
            &offer,
            Grant {
                metrics: true,
                ..Default::default()
            }
        )
        .is_err()
    );
    fakes.check(&[], &[]);
    host.invoke_module_setting_action(ID, "test", &values)
        .unwrap();
    fakes.check(&["selected"], &["Bearer sk-lf-original"]);
    assert!(
        host.module_settings_schema(ID)
            .unwrap()
            .items()
            .any(|item| matches!(item, factory_module_api::settings::SettingsItem::InfoRow(_)))
    );
    host.approve_exporter(&offer, grant).unwrap();
    t.start(Operation::Chat).finish(Outcome::Success);
    let in_flight = t.start(Operation::Run);
    host.set_module_enabled(ID, false).unwrap();
    assert!(t.health(ID).is_none());
    host.set_module_enabled(ID, true).unwrap();
    host.approve_exporter(&offer, grant).unwrap();
    in_flight.finish(Outcome::Success);
    let mut changed = values.clone();
    changed.insert("region".into(), json!("eu"));
    host.save_module_settings(ID, &changed).unwrap();
    assert!(host.approve_exporter(&offer, grant).is_err());
    assert!(t.health(ID).is_none());
    host.save_module_settings(ID, &values).unwrap();
    fakes.put("selected", "sk-lf-rotated");
    grant.capture.tools = false;
    for _ in 0..2 {
        host.approve_exporter(&offer, grant).unwrap();
    }
    t.start(Operation::Chat).finish(Outcome::Success);
    let mut run = t.start(Operation::Run);
    run.fields().content.prompt = Some("private-prompt".into());
    run.child(Operation::Tool).finish(Outcome::Success);
    run.finish(Outcome::Success);
    t.shutdown_and_wait_for_tests();
    fakes.check(
        &["selected", "selected"],
        &["Bearer sk-lf-original", "Bearer sk-lf-rotated"],
    );
    let traces = lock(&fakes.traces);
    assert_eq!(traces.len(), 1);
    assert_eq!(
        traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let stored = host.module_settings(ID).unwrap();
    let direct = lock(&fakes.direct);
    let json = json!([other.records(), *direct]).to_string();
    assert!(json.contains("private-prompt"));
    assert!(!json.contains("langfuse") && !json.contains("sk-lf-"));
    let root_id = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["spanId"];
    assert!(direct.iter().any(|d| {
        d["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| &s["spanId"] == root_id)
    }));
    let serialized = json!([stored, other.records(), *traces]).to_string();
    assert!(!serialized.contains("sk-lf-") && !serialized.contains("private-prompt"));
    assert_eq!(other.spans().len(), 6);
    drop(traces);
    host.set_picked_secret(&id, SettingsScope::Global, "settings/api_key", None)
        .unwrap();
    changed.remove("api_key");
    host.save_module_settings(ID, &changed).unwrap();
    assert!(host.exporter_offer(ID).unwrap().is_none());
    let (_other_home, other_host, other_keys) = fixture();
    assert!(other_host.exporter_offer(ID).unwrap().is_none());
    assert!(other_host.module_settings(ID).unwrap().is_empty());
    other_keys.check(&[], &[]);
}
