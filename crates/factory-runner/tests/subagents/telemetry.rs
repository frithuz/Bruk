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
meta:
  bruk:
    name: Review
    telemetry:
      schema_version: 1
      workflow_id: example.review
      steps: {work/main/lead/lead: example.lead, ask/ask: example.ask}
      events:
        example.reviewed: {fields: {work_unit: {type: reference}}}
        example.joined: {fields: {}}
        example.rechecked: {fields: {work_unit: {type: reference}}}
        example.called: {fields: {work_unit: {type: reference}}}
initial: work
states:
  work:
    type: parallel
    states:
      main:
        initial: lead
        states:
          lead:
            meta: {bruk: {on_completion: {lead: {example.reviewed: {work_unit: item_private}}}}}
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
            meta: {bruk: {on_completion: {inspect: {example.reviewed: {work_unit: item_private}}}}}
            invoke:
              id: inspect
              src: bruk.agent
              input: {agent: helper, provider: claude, prompt: Review.}
              onDone: {target: done}
          done: {type: final}
    onDone: {target: approve, meta: {bruk: {emit: {example.joined: {}}}}}
  approve:
    invoke: {id: approve, src: bruk.gate, onDone: {target: recheck}}
  recheck:
    meta: {bruk: {on_completion: {verify: {example.rechecked: {work_unit: item_private}}}}}
    invoke:
      id: verify
      src: bruk.agent
      input: {agent: helper, provider: claude, prompt: Confirm.}
      onDone: {target: probe}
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
    meta: {bruk: {on_completion: {ask: {example.called: {work_unit: item_private}}}}}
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
    let mut workflow = vec![];
    let mut revised = None;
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
        let logs = host.telemetry.record_workflow("workflow-logs");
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
        if reopen {
            let file = fixture.repo.join(BRUK_CONFIG_DIR).join("agents/helper.md");
            let source = fs::read_to_string(&file).unwrap();
            fs::write(file, format!("{source}PRIVATE_AGENT_CANARY\n")).unwrap();
        }
        let mut req = fixture.request(Duration::from_secs(10));
        // Change the project catalog on restart without changing
        // files in the checkout where approval was requested.
        req.use_isolated_worktrees = true;
        if reopen {
            revised = factory_workflows::events::agent_sha256(
                &req.catalog,
                &req.catalog.resolve_agent("helper").unwrap(),
            );
        }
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
            assert_ne!(state.working_dir, fixture.repo);
            assert!(!state.working_dir.join("tried").exists());
        } else {
            assert_eq!(
                outcome,
                Some((
                    RunExecutionState::Succeeded,
                    None,
                    STEP_TOKENS + 4 * CHILD_TOKENS + 17,
                    123
                ))
            );
        }
        records.extend(sink.records());
        workflow.extend(logs.records());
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
    use factory_workflows::events::{Data, Provenance};
    assert_eq!(workflow.len(), 6, "{workflow:?}");
    let Data::Metadata(launch) = &workflow[0].data else {
        panic!()
    };
    assert_eq!(launch.models.len(), 4);
    assert!(revised.is_some());
    assert!(launch.agents.iter().all(|a| a.sha256 != revised));
    let requested = launch
        .models
        .iter()
        .find(|m| m.step_id.as_deref() == Some("example.ask"))
        .unwrap();
    assert_eq!(requested.provider, model.fields.provider);
    assert_eq!(requested.model, model.fields.requested_model);
    assert!(launch.agents.len() >= 2);
    assert!(
        launch
            .modules
            .iter()
            .any(|m| m.id.as_deref() == Some("bruk.openrouter"))
    );
    let mut lanes = std::collections::BTreeSet::new();
    let mut units = Vec::new();
    for record in &workflow[1..] {
        let Data::Event(event) = &record.data else {
            panic!()
        };
        let context = &event.execution;
        assert_eq!(record.run_id, root.context.trace_id);
        if event.name == "example.joined" {
            assert!(context.step_execution_id.is_none());
            continue;
        }
        units.push(&event.fields["work_unit"]);
        let span = spans
            .iter()
            .find(|s| s.operation == Op::Step && record.trace.as_ref() == Some(&s.context))
            .unwrap();
        assert_eq!(span.fields.step_execution_id, context.step_execution_id);
        assert!(context.duration_ns.is_some());
        assert!(context.environment.is_none());
        if event.name == "example.called" {
            assert_eq!(context.reported_model, model.fields.reported_model);
            assert!(context.reported_model.is_some());
            assert_eq!(context.step_execution_id, model.fields.step_execution_id);
        } else if event.name == "example.rechecked" {
            assert_eq!(event.provenance, Provenance::AgentClaim);
            assert_eq!(context.agent_sha256, revised);
            assert!(context.lane_id.is_none());
        } else {
            assert_eq!(event.provenance, Provenance::AgentClaim);
            assert!(lanes.insert(context.lane_id.as_ref().unwrap()));
            assert!(context.agent_sha256.is_some());
            assert!(
                launch
                    .agents
                    .iter()
                    .any(|a| a.sha256 == context.agent_sha256)
            );
        }
    }
    assert_eq!(lanes.len(), 2);
    assert_eq!(units.len(), 4);
    assert!(units.iter().all(|unit| *unit == units[0]));
    let bytes = serde_json::to_string(&workflow).unwrap();
    for private in ["CANARY", "item_private", "cost_micros", "tokens"] {
        assert!(!bytes.contains(private));
    }
    assert_eq!(model.fields.usage.as_ref().unwrap().cost_micros, Some(123));
    let tokens: f64 = records
        .iter()
        .filter_map(|r| match r {
            Record::Metric(m) if m.name == "bruk.usage.tokens" => Some(m.value),
            _ => None,
        })
        .sum();
    assert_eq!(tokens, (STEP_TOKENS + 4 * CHILD_TOKENS + 17) as f64);
    assert!(!serde_json::to_string(&records).unwrap().contains("CANARY"));
}
