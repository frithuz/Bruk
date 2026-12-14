//! Workflow steps through the same host API the editor and runner use.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};

use super::*;
use factory_module_api::{
    ProgressSink, StepTypeId,
    agent::UsageReport,
    services::{DownloadOutcome, HttpMethod, HttpResponse, HttpService, SessionEnvToken},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogEntry, StepLogSink, StepPort, StepTypeDescriptor,
        StepValueType, WorkflowStepHandler,
    },
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_module_openrouter::ModelCall;
use factory_modules::{SessionEnvironment, StepRunRequest, StepTypeInfo};
use serde_json::Value;

const BUILD: &str = "acme.steps/build";
const MODEL: &str = "acme.steps/model_call";

pub(super) struct Kit;

impl Module for Kit {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.steps"), "Steps", "1")
            .with_capability(Capability::AgentEnvironment)
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Notifications)
            .with_step_type(StepTypeId::from_static("build"))
            .with_step_type(ModelCall.descriptor().id)
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(Build::default()), Arc::new(OfflineModel)]
    }
}

#[derive(Default)]
struct Build {
    stopped: CancelToken,
    tokens: Mutex<Vec<SessionEnvToken>>,
    receipt: Mutex<Option<Evidence>>,
}

impl OperationVerifier for Build {
    fn lookup(&self, _: OperationId, _: &CancelToken) -> Result<Option<Evidence>, ModuleError> {
        // A provider returning its most recent receipt, even for another
        // attempt. The host must check the ID on the receipt itself.
        Ok(self.receipt.lock().unwrap().clone())
    }
}

impl WorkflowStepHandler for Build {
    fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
        Some(self)
    }

    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("build"), "Build", "B")
            .with_input(StepPort::text("target", "Target").with_required(true))
            .with_input(StepPort::new("jobs", "Jobs", StepValueType::Integer))
            .with_output(StepPort::text("artifact", "Artifact"))
            .with_output(StepPort::new("count", "Count", StepValueType::Integer))
    }

    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("build", "Build options")
                .with_item(Field::new("target", "Target", FieldKind::text()).with_required(true))
                .with_item(
                    Field::new("jobs", "Jobs", FieldKind::integer(Some(1), Some(8)))
                        .with_default(json!(2)),
                ),
        ))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let env = ctx.environment().agent_env(&request.env_token)?;
        let key = env.get("BUILD_KEY").unwrap();
        let target = request.text_input("target").unwrap();
        match target {
            "accepted" | "rejected" | "blocked" | "unknown" | "leaked" => {
                let id = request.operation_id.unwrap();
                let outcome = match target {
                    "accepted" | "leaked" => {
                        let artifact = if target == "leaked" { key } else { "bundle" };
                        fs::write(request.working_dir.join("build"), "bundle").unwrap();
                        Verification::Completed(json!({
                            "output":"built", "status":"ok", "exit_code":0,
                            "artifact":artifact, "count":request.integer_input("jobs")
                        }))
                    }
                    "rejected" => {
                        Verification::Failed(json!({"message":"queue closed", "code":"offline"}))
                    }
                    "blocked" => Verification::NeverExecuted,
                    _ => Verification::Unknown,
                };
                *self.receipt.lock().unwrap() = Some(Evidence::new(id, outcome));
                return Err(ModuleError::Interrupted);
            }
            "failed" => {
                // An invocation after both lanes have ended must not inherit either token.
                let tokens = self.tokens.lock().unwrap();
                assert_eq!(tokens.len(), 2);
                assert_ne!(tokens[0], tokens[1]);
                for old in tokens.iter() {
                    assert!(ctx.environment().agent_env(old).is_err());
                }
                log.error(&format!("Rejected {key}"));
                return Ok(StepExecOutcome::failed(format!("Build refused {key}")));
            }
            "error" => return Err(ModuleError::other(format!("Build unavailable {key}"))),
            "undeclared" => return Ok(StepExecOutcome::succeeded("ok").with_output("extra", key)),
            "invalid" => return Ok(StepExecOutcome::succeeded("ok").with_output("count", "many")),
            _ => {}
        }

        let (attempt, operation, jobs, secret) = match request.step_id.as_str() {
            "left" => (2, 0x51, 2, OWNED),
            "right" => (3, 0xab, 7, PICKED),
            _ => unreachable!(),
        };
        assert_eq!(target, request.step_id);
        assert_eq!(request.step_name, format!("Build {target}"));
        assert_eq!(request.run_id, "run-12");
        assert_eq!(request.project_id, Some(7));
        assert_eq!(request.project_name, "Demo");
        assert_eq!(request.issue_number, Some(41));
        assert_eq!(request.attempt, Some(attempt));
        assert_eq!(
            request.operation_id,
            Some(OperationId::from_digest([operation; 32]))
        );
        assert_eq!(request.integer_input("jobs"), Some(jobs));
        assert_eq!(env.get("LANE"), Some(target));
        assert_eq!(key, secret);
        self.tokens.lock().unwrap().push(request.env_token.clone());
        fs::write(request.working_dir.join("artifact"), target).unwrap();
        log.info(&format!("{target} started {key}"));
        if target == "left" {
            assert!(cancel.wait_timeout(WAIT * 2));
            self.stopped.cancel();
            return Err(ModuleError::Cancelled);
        }
        // The other lane's Stop must reach its handler without ending this one.
        assert!(self.stopped.wait_timeout(WAIT * 2));
        assert!(!cancel.is_cancelled());
        let current = ctx.environment().agent_env(&request.env_token)?;
        assert_eq!(current.get("BUILD_KEY"), Some(secret));
        log.warning(&format!("{target} finished {key}"));
        Ok(StepExecOutcome::succeeded(format!("{target} built {key}"))
            .with_output("artifact", format!("{target}-{key}"))
            .with_output("count", jobs.to_string())
            .with_usage(UsageReport::default().with_input_tokens(5)))
    }
}

fn receipts(host: &ModuleHost, root: &Path) {
    let cancel = CancelToken::new();
    let first = OperationId::from_digest([1; 32]);
    assert_eq!(host.verify_step(BUILD, first, &cancel), None);
    let env = SessionEnvironment::new().with_secret("BUILD_KEY", OWNED);
    let dispatch = |target, id| {
        let request = StepRunRequest::new("check", root)
            .with_inputs(SettingsMap::from([("target".into(), json!(target))]))
            .with_operation_id(id)
            .with_environment(env.clone());
        assert_eq!(
            host.run_step(BUILD, request, &|_| {}, &cancel),
            Err(HostError::Module(ModuleError::Interrupted))
        );
    };
    dispatch("accepted", first);
    let complete = Evidence::new(
        first,
        Verification::Completed(json!({
            "output":"built", "status":"ok", "exit_code":0, "artifact":"bundle", "count":2
        })),
    );
    assert_eq!(host.verify_step(BUILD, first, &cancel), Some(complete));
    assert_eq!(fs::read_to_string(root.join("build")).unwrap(), "bundle");
    assert_eq!(host.verify_step(MODEL, first, &cancel), None);
    for (n, target, outcome) in [
        (
            2,
            "rejected",
            Verification::Failed(json!({"message":"queue closed", "code":"offline"})),
        ),
        (3, "blocked", Verification::NeverExecuted),
        (4, "unknown", Verification::Unknown),
    ] {
        let id = OperationId::from_digest([n; 32]);
        dispatch(target, id);
        assert_eq!(host.verify_step(BUILD, first, &cancel), None);
        assert_eq!(
            host.verify_step(BUILD, id, &cancel),
            Some(Evidence::new(id, outcome))
        );
    }
    let leaked = OperationId::from_digest([5; 32]);
    dispatch("leaked", leaked);
    host.with_redactor(Arc::new(env.redactor()), || {
        assert_eq!(host.verify_step(BUILD, leaked, &cancel), None);
    });
}

fn lanes(host: &ModuleHost, root: &Path) {
    let request = |name: &str, attempt, operation, key: &str| {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        let mut values = SettingsMap::from([("target".into(), json!(name))]);
        if name == "right" {
            values.insert("jobs".into(), json!("7"));
        }
        StepRunRequest::new(name, dir)
            .with_step_name(format!("Build {name}"))
            .with_run_id("run-12")
            .with_operation_id(OperationId::from_digest([operation; 32]))
            .with_attempt(Some(attempt))
            .with_project(Some(7), "Demo")
            .with_issue_number(Some(41))
            .with_inputs(values)
            .with_environment(
                SessionEnvironment::new()
                    .with_plain_var("LANE", name)
                    .with_secret("BUILD_KEY", key),
            )
    };
    let (left, left_log) = mpsc::channel();
    let (right, right_log) = mpsc::channel();
    let stop = CancelToken::new();
    thread::scope(|scope| {
        let first = scope.spawn(|| {
            host.run_step(
                BUILD,
                request("left", 2, 0x51, OWNED),
                &|entry| left.send(entry).unwrap(),
                &stop,
            )
        });
        let second = scope.spawn(|| {
            host.run_step(
                BUILD,
                request("right", 3, 0xab, PICKED),
                &|entry| right.send(entry).unwrap(),
                &CancelToken::new(),
            )
        });
        // Both logs must arrive while the handlers are blocked, before either returns.
        for (events, name) in [(&left_log, "left"), (&right_log, "right")] {
            assert_eq!(
                events.recv_timeout(WAIT).unwrap(),
                StepLogEntry::info(format!("{name} started [secret:BUILD_KEY]"))
            );
        }
        stop.cancel();
        assert_eq!(
            first.join().unwrap(),
            Err(HostError::Module(ModuleError::Cancelled))
        );
        assert_eq!(
            second.join().unwrap().unwrap(),
            StepExecOutcome::succeeded("right built [secret:BUILD_KEY]")
                .with_output("artifact", "right-[secret:BUILD_KEY]")
                .with_output("count", "7")
                .with_usage(UsageReport::default().with_input_tokens(5))
        );
    });
    assert_eq!(
        right_log.try_recv().unwrap(),
        StepLogEntry::warning("right finished [secret:BUILD_KEY]")
    );
    assert!(left_log.try_recv().is_err() && right_log.try_recv().is_err());
    for lane in ["left", "right"] {
        assert_eq!(
            fs::read_to_string(root.join(lane).join("artifact")).unwrap(),
            lane
        );
    }
}

fn failures(host: &ModuleHost, root: &Path, remote: bool) {
    let logs = Mutex::new(Vec::new());
    let run = |inputs: Value| {
        let request = StepRunRequest::new("check", root)
            .with_inputs(serde_json::from_value(inputs).unwrap())
            .with_environment(SessionEnvironment::new().with_secret("BUILD_KEY", OWNED));
        host.run_step(
            BUILD,
            request,
            &|entry| logs.lock().unwrap().push(entry),
            &CancelToken::new(),
        )
    };
    for inputs in [
        json!({}),
        json!({"target":"x","jobs":9}),
        json!({"target":"x","jobs":true}),
        json!({"target":"x","extra":1}),
    ] {
        assert!(matches!(
            run(inputs),
            Err(HostError::InvalidStepInputs { .. })
        ));
    }
    assert_eq!(
        run(json!({"target":"failed"})),
        Ok(StepExecOutcome::failed("Build refused [secret:BUILD_KEY]"))
    );
    assert_eq!(
        run(json!({"target":"error"})),
        Err(HostError::Module(ModuleError::other(
            "Build unavailable [secret:BUILD_KEY]"
        )))
    );
    if remote {
        for target in ["invalid", "undeclared"] {
            assert_eq!(
                run(json!({"target":target})),
                Err(HostError::Module(ModuleError::Interrupted))
            );
        }
    }
    assert_eq!(
        logs.into_inner().unwrap(),
        [StepLogEntry::error("Rejected [secret:BUILD_KEY]")]
    );
}

// Keep the real ModelCall request, parser, usage accounting and picked-secret
// lookup. Replace only its HTTPS service with one confined to the test server.
struct OfflineModel;

impl WorkflowStepHandler for OfflineModel {
    fn descriptor(&self) -> StepTypeDescriptor {
        ModelCall.descriptor().with_writes(false)
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        ModelCall.settings_schema(ctx)
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let vars = ctx.environment().project_plain_vars(&request.env_token)?;
        let port = vars["MOCK_PORT"].parse().unwrap();
        let services = ctx.services().clone().with_http(Arc::new(Loopback(port)));
        let offline = ModuleContext::new(ctx.module_id().clone(), ctx.host().clone(), services);
        ModelCall.execute(&offline, request, log, cancel)
    }
}

struct Loopback(u16);

impl HttpService for Loopback {
    fn send(&self, request: HttpRequest, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(WAIT))
            .build()
            .into();
        let mut post = agent.post(format!(
            "http://127.0.0.1:{}/api/v1/chat/completions",
            self.0
        ));
        for (name, value) in request.headers {
            post = post.header(name, value);
        }
        let mut reply = post.send(request.body.unwrap().as_slice()).unwrap();
        Ok(HttpResponse::new(
            reply.status().as_u16(),
            request.url,
            reply.body_mut().read_to_vec().unwrap(),
        ))
    }

    fn get(&self, _: HttpRequest, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        unreachable!()
    }

    fn download_file(
        &self,
        _: DownloadRequest,
        _: &dyn ProgressSink,
        _: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        unreachable!()
    }
}

fn answer(listener: TcpListener) {
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(&stream);
    let mut lines = reader.by_ref().lines().map(Result::unwrap);
    assert_eq!(
        lines.next().unwrap(),
        "POST /api/v1/chat/completions HTTP/1.1"
    );
    let headers: std::collections::BTreeMap<_, _> = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once(':').unwrap();
            (key.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect();
    assert_eq!(headers["authorization"], format!("Bearer {PICKED}"));
    let mut body = vec![0; headers["content-length"].parse().unwrap()];
    reader.read_exact(&mut body).unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        request,
        json!({
            "model":"example/unit", "max_tokens":50, "stream":true,
            "messages":[{"role":"user","content":"Summarize"}]
        })
    );
    let reply = json!({
        "model":"example/unit",
        "choices":[{"message":{"content":format!("Answer {PICKED}")},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":12,"prompt_tokens_details":{"cached_tokens":4},
                 "completion_tokens":7,"completion_tokens_details":{"reasoning_tokens":2},
                 "cost":0.000123}
    })
    .to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
    .unwrap();
}

fn model(host: &ModuleHost, root: &Path) -> StepExecOutcome {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let request = StepRunRequest::new("ask", root)
        .with_project(Some(7), "Demo")
        .with_inputs(SettingsMap::from([
            ("prompt".into(), json!("Summarize")),
            ("max_tokens".into(), json!("50")),
            ("api_key".into(), json!("router-key")),
            ("model".into(), json!("example/unit")),
        ]))
        .with_environment(SessionEnvironment::new().with_plain_var("MOCK_PORT", port.to_string()));
    host.set_picked_secret(
        &Kit.manifest().id,
        PROJECT,
        "workflow/chat/ask/api_key",
        Some("router-key"),
    )
    .unwrap();
    assert!(matches!(
        host.run_step(
            MODEL,
            request.clone().with_project(Some(8), "Other"),
            &|_| {},
            &CancelToken::new()
        ),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    let server = thread::spawn(move || answer(listener));
    let log = Mutex::new(Vec::new());
    let reply = host
        .run_step(
            MODEL,
            request,
            &|entry| log.lock().unwrap().push(entry),
            &CancelToken::new(),
        )
        .unwrap();
    server.join().unwrap();
    let log = log.into_inner().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(
        log[0],
        StepLogEntry::info("Asking example/unit through OpenRouter")
    );
    assert!(reply.is_success() && reply.summary.starts_with("Answer "));
    assert_redacted(&format!("{reply:?} {log:?}"));
    assert_eq!(reply.outputs["finish_reason"], "stop");
    assert_eq!(reply.outputs["cost"], "0.000123");
    assert_eq!(
        reply.usage,
        Some(
            UsageReport::default()
                .with_model("example/unit")
                .with_input_tokens(8)
                .with_cache_read_tokens(4)
                .with_output_tokens(5)
                .with_reasoning_tokens(2)
                .with_cost_micros(123)
        )
    );
    reply
}

fn exercise(remote: bool) -> (Vec<StepTypeInfo>, StepExecOutcome) {
    let root = tempfile::tempdir().unwrap();
    let window = Arc::new(Window::default());
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()).with_picked_secrets(window.clone()),
        if remote { vec![] } else { vec![Arc::new(Kit)] },
    ));
    if remote {
        install(&host, root.path(), "steps-peer", &Kit);
        start_peer(&host);
    }
    let types = host.step_types();
    assert_eq!(types.len(), 2);
    assert_eq!(types[0].uses, BUILD);
    assert_eq!(types[0].descriptor, Build::default().descriptor());
    assert!(types[0].descriptor.writes);
    assert_eq!(types[0].schema.defaults()["jobs"], 2);
    assert_eq!(types[1].uses, MODEL);
    assert!(!types[1].descriptor.writes);
    assert_eq!(host.step_type(MODEL).as_ref(), Some(&types[1]));
    lanes(&host, root.path());
    receipts(&host, root.path());
    failures(&host, root.path(), remote);
    let reply = model(&host, root.path());
    assert_eq!(*window.reads.lock().unwrap(), ["router-key"]);
    let id = Kit.manifest().id;
    if remote {
        host.set_package_enabled(&id, false).unwrap();
    } else {
        host.set_module_enabled(id.as_str(), false).unwrap();
    }
    assert!(host.step_types().is_empty());
    assert!(!host.module_for_step_type(BUILD).unwrap().enabled);
    host.shutdown();
    (types, reply)
}

pub(super) fn parity() {
    assert_eq!(exercise(false), exercise(true));
}
