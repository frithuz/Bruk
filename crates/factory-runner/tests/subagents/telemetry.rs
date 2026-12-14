//! A durable workflow through both ACP and the shipped OpenRouter handler.
//! The remote model, credential and HTTP services are local test doubles.
use super::*;
use factory_module_api::{
    ModuleSettingsHandler,
    services::{HttpMethod, SettingsScope},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepTypeDescriptor, WorkflowStepHandler,
    },
    testing::{HttpFixture, TestHost},
};
use factory_modules::telemetry::{Operation as Op, Outcome, Record};
use factory_modules::testing::OtlpReceiver;
use factory_runner::chart::{Launch, resume_info, spawn};
use factory_workflow_runtime::journal::{Journal, Phase, Store};

struct Router(Arc<dyn Module>, Arc<TestHost>);
impl Module for Router {
    fn manifest(&self) -> ModuleManifest {
        self.0.manifest()
    }
    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        self.0.settings_handler()
    }
    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(Completion(
            self.0.step_handlers().remove(0),
            self.1.clone(),
        ))]
    }
}

struct Completion(Arc<dyn WorkflowStepHandler>, Arc<TestHost>);
impl WorkflowStepHandler for Completion {
    fn descriptor(&self) -> StepTypeDescriptor {
        self.0.descriptor()
    }
    fn execute(
        &self,
        _: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        self.0.execute(&self.1.context(), request, log, cancel)
    }
}

struct Disk(PathBuf);
impl Store for Disk {
    fn commit(&self, journal: &Journal, _: &[String]) -> Result<(), String> {
        journal.verify()?;
        fs::write(&self.0, serde_json::to_vec(journal).unwrap()).map_err(|e| e.to_string())
    }
}
impl Disk {
    fn load(&self) -> Journal {
        serde_json::from_slice(&fs::read(&self.0).unwrap()).unwrap()
    }
}

const FLOW: &str = r#"
id: review
meta: {bruk: {name: Review}}
initial: work
states:
  work:
    type: parallel
    states:
      main:
        initial: lead
        states:
          lead:
            invoke:
              id: lead
              src: bruk.agent
              input: {agent: lead, provider: claude, prompt: Lead the work.}
              onDone: {target: done}
          done: {type: final}
      second:
        initial: check
        states:
          check:
            invoke:
              id: inspect
              src: bruk.agent
              input: {agent: helper, provider: claude, prompt: Review.}
              onDone: {target: done}
          done: {type: final}
    onDone: {target: approve}
  approve:
    invoke: {id: approve, src: bruk.gate, onDone: {target: probe}}
  probe:
    invoke:
      id: check
      src: bruk.shell
      input: {command: 'test -f tried || { touch tried; exit 7; }'}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.exit_code == 0"}}
          target: ask
        - target: wait
  wait:
    after:
      30ms: {target: probe}
  ask:
    invoke:
      id: ask
      src: module/bruk.openrouter/model_call
      input: {prompt: CONTENT_CANARY, model: example/requested}
      onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn a_recovered_workflow_links_queued_children_and_generation_to_the_original_trace() {
    let queued = Arc::new(Flag::default());
    let fixture = fixture(Agent::Claude, move |turn| {
        if turn.prompt_text() != STEP_PROMPT {
            if turn.prompt_text() == "First." {
                assert!(queued.wait())
            }
            turn.message("Reviewed");
            return FakeTurnEnd::end_turn().with_usage(child_usage());
        }
        let server = turn.mcp_server("bruk").unwrap();
        let first = delegate(&server, "delegate_to_helper", "First.");
        let second = delegate(&server, "delegate_to_scout", "Second.");
        queued.set();
        let (answers, _) = collect(&server, vec![first, second]);
        assert_eq!(answers.matches("Reviewed").count(), 2, "{answers}");
        turn.tool_call(
            json!({"toolCallId":"failed-1","title":"Read","kind":"read","status":"failed"}),
        );
        turn.message("Checked");
        FakeTurnEnd::end_turn().with_usage(step_usage())
    });
    let home = fixture._home.path();
    let router = factory_modules::offline_builtin_modules()
        .into_iter()
        .find(|m| m.manifest().id.as_str() == "bruk.openrouter")
        .unwrap();
    let services = Arc::new(TestHost::for_module(router.as_ref(), home));
    services.secrets().insert_picked("key", "KEY_CANARY");
    services
        .settings()
        .set_value(SettingsScope::Global, "api_key", "key");
    let reply = json!({"model":"example/returned","choices":[{"message":{"content":"OK"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":10,"completion_tokens":7,"cost":0.000123}});
    services.http().respond_once(
        HttpMethod::Post,
        "https://openrouter.ai/api/v1/chat/completions",
        HttpFixture::json(&reply),
    );
    let disk = Arc::new(Disk(home.join("journal.json")));
    let mut records = vec![];
    let receiver = OtlpReceiver::default();
    for reopen in [false, true] {
        let host = Arc::new(ModuleHost::start(
            receiver.attach(
                ModuleHostConfig::new(home.join("modules"))
                    .with_mcp_relay(McpRelay::new(RELAY, Vec::<String>::new())),
            ),
            vec![
                Arc::new(AgentModule(fixture.provider.clone())),
                Arc::new(Router(router.clone(), services.clone())),
            ],
        ));
        assert!(host.failures().is_empty(), "{:?}", host.failures());
        let sink = host.telemetry.record("workflow");
        host.direct_otlp(
            OtlpReceiver::TRACES,
            "fixture",
            factory_modules::telemetry::Grant {
                traces: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        let mut req = fixture.request(Duration::from_secs(10));
        req.agent_modules = AgentModules::new(
            ModuleHostSlot::running(host.clone()),
            [AgentProviderId::from_static("claude")],
        );
        req.subagents.project_limit = Some(1);
        for step in host.step_types() {
            req.catalog
                .charts
                .registry
                .module(
                    step.module_id,
                    &step.descriptor,
                    &router.manifest().capabilities,
                )
                .unwrap();
        }
        req.workflow =
            WorkflowDef::parse_yaml("review", FLOW, DefinitionOrigin::BuiltIn, "review.yaml")
                .unwrap();
        let registry = req.catalog.charts.registry.clone();
        let frozen = req.catalog.charts.freeze_document(&req.workflow).unwrap();
        let journal = reopen.then(|| disk.load());
        if let Some(saved) = &journal {
            assert_eq!(saved.phase(), Phase::Held);
            req.resume = Some(resume_info(saved.checkpoint().host()));
        }
        let (control, events) = spawn(
            req,
            Launch {
                frozen,
                registry: registry.clone(),
                journal,
                store: disk.clone(),
                task: "Review".into(),
                input_keys: vec![],
            },
        );
        let mut approval = None;
        let mut outcome = None;
        loop {
            match events.recv_timeout(Duration::from_secs(30)) {
                Ok(RunnerEvent::ApprovalRequested { gate_id, .. }) => {
                    assert!(!reopen);
                    approval = Some(gate_id);
                    control.interrupt();
                }
                Ok(RunnerEvent::RunFinished {
                    status,
                    error,
                    total_tokens,
                    total_cost_micros,
                    ..
                }) => {
                    outcome = Some((status, error, total_tokens, total_cost_micros));
                }
                Ok(_) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(_) => panic!("workflow timed out"),
            }
        }
        if !reopen {
            let approval = approval.unwrap_or_else(|| panic!("no approval requested: {outcome:?}"));
            let mut journal = disk.load();
            let checkpoint = journal.checkpoint();
            let mut state = checkpoint.host().clone();
            let session = checkpoint.restore(&registry).unwrap();
            let [gate] = session.execution.pending() else {
                panic!("expected one pending gate after interruption: {outcome:?}");
            };
            assert_eq!(approval, gate.gate_id().unwrap());
            state.gate_answers.insert(
                approval,
                factory_workflows::GateAnswer::Approve { note: None },
            );
            journal.undispatched(&gate.id);
            journal
                .commit(&session, &state, Phase::Held, disk.as_ref(), &[])
                .unwrap();
            assert!(!fixture.repo.join("tried").exists());
        } else {
            assert_eq!(
                outcome,
                Some((
                    RunExecutionState::Succeeded,
                    None,
                    STEP_TOKENS + 3 * CHILD_TOKENS + 17,
                    123
                ))
            );
        }
        records.extend(sink.records());
        host.telemetry.shutdown_and_wait_for_tests();
    }
    assert_eq!(services.http().requests().len(), 1);
    assert_eq!(disk.load().phase(), Phase::Completed);
    let spans: Vec<_> = records
        .iter()
        .filter_map(|r| {
            if let Record::Trace(s) = r {
                Some(s)
            } else {
                None
            }
        })
        .collect();
    let root = spans.iter().find(|s| s.operation == Op::Run).unwrap();
    assert_eq!(root.outcome, Outcome::Success);
    let wire = receiver.into_spans();
    assert_eq!(wire.len(), spans.len());
    assert!(!serde_json::to_string(&wire).unwrap().contains("CANARY"));
    for span in &spans {
        let row = wire
            .iter()
            .find(|s| s["spanId"] == span.context.span_id)
            .unwrap();
        assert_eq!(row["traceId"], root.context.trace_id);
        assert_eq!(row["name"], span.operation.as_str());
        assert_eq!(row["parentSpanId"].as_str(), span.parent_id.as_deref());
        assert_eq!(row["startTimeUnixNano"], span.start_ns.to_string());
        assert_eq!(row["endTimeUnixNano"], span.end_ns.to_string());
        assert!(span.start_ns <= span.end_ns);

        assert_eq!(span.context.trace_id, root.context.trace_id);
        if span.operation != Op::Run {
            assert!(
                spans
                    .iter()
                    .any(|s| Some(&s.context.span_id) == span.parent_id.as_ref()),
                "missing parent of {:?}",
                span.operation
            );
        }
    }
    let count = |op| spans.iter().filter(|s| s.operation == op).count();
    for (op, expected) in [
        (Op::Run, 1),
        (Op::Resume, 1),
        (Op::Lane, 2),
        (Op::Delegation, 2),
        (Op::Queue, 1),
        (Op::Shell, 2),
        (Op::ModelRequest, 1),
        (Op::HttpAttempt, 1),
    ] {
        assert_eq!(count(op), expected, "{op:?}");
    }
    assert!(
        spans
            .iter()
            .any(|s| s.operation == Op::Tool && s.outcome == Outcome::Failure)
    );
    assert!(spans.iter().any(|s| s.operation == Op::Step
        && s.fields.attempt == Some(2)
        && s.outcome == Outcome::Success));
    let model = spans
        .iter()
        .find(|s| s.operation == Op::ModelRequest)
        .unwrap();
    assert_ne!(model.fields.reported_model, model.fields.requested_model);
    assert_eq!(model.fields.usage.as_ref().unwrap().cost_micros, Some(123));
    let tokens: f64 = records
        .iter()
        .filter_map(|r| match r {
            Record::Metric(m) if m.name == "bruk.usage.tokens" => Some(m.value),
            _ => None,
        })
        .sum();
    assert_eq!(tokens, (STEP_TOKENS + 3 * CHILD_TOKENS + 17) as f64);
    assert!(!serde_json::to_string(&records).unwrap().contains("CANARY"));
}
