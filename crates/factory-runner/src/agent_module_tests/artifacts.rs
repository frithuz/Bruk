use super::*;
use crate::chart::{Launch, spawn};
use factory_config::profile;
use factory_module_api::{
    Capability, StepTypeId,
    definitions::DefinitionBundle,
    exporter::{Ack, Batch, Contribution, Destination, Exporter},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
};
use factory_modules::telemetry::{Capture, Grant, Operation, Recording};
use factory_modules::testing::OtlpReceiver;
use factory_storage::{JournalStore, ProjectDatabase};
use factory_workflow_runtime::execution::{Execution, VisitResult};
use factory_workflows::{
    catalog::Catalog,
    definitions::{DefinitionOrigin, WorkflowDef},
    registry::Registry,
};

const MODULE: &str = "https://subscriber.invalid/collect";
const VISIBLE_REPLY: &str = "ordinary visible reply";

struct Subscriber;
impl Module for Subscriber {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("local.subscriber"), "Subscriber", "1")
            .with_capability(Capability::network(["subscriber.invalid"]))
            .with_exporter(Contribution {
                version: 1,
                traces: true,
                metrics: false,
                links: false,
            })
    }
    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Subscriber))
    }
}

impl Exporter for Subscriber {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Some(Destination {
            endpoint: MODULE.into(),
            project: "privacy".into(),
        }))
    }
    fn export(&self, _: &ModuleContext, batch: &Batch, _: &CancelToken) -> Ack {
        // Forward the complete callback, so even data a normal exporter might omit is tested.
        Ack::Post {
            json: serde_json::to_string(batch).unwrap(),
        }
    }
}

struct Check;
impl Module for Check {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("local.check"), "Local", "1.0.0")
            .with_capability(Capability::AgentEnvironment)
            .with_step_type(StepTypeId::from_static("check"))
    }
    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(Check)]
    }
}

impl WorkflowStepHandler for Check {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("check"), "Check", "C")
            .with_output(StepPort::text("answer", "Answer"))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        _: &dyn StepLogSink,
        _: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let env = ctx.environment().agent_env(&request.env_token)?;
        let inputs = Path::new(env.get("BRUK_INPUT_DIR").unwrap());
        let outputs = Path::new(env.get("BRUK_OUTPUT_DIR").unwrap());
        assert_eq!(fs::read_dir(inputs).unwrap().count(), 1);
        assert_eq!(
            fs::read_to_string(inputs.join("result")).unwrap(),
            "implemented"
        );
        fs::write(outputs.join("receipt"), "verified").unwrap();
        Ok(StepExecOutcome::succeeded("checked").with_output("answer", "ok"))
    }
}

const INNER: &str = r#"
id: inner
meta:
  bruk:
    artifacts:
      inputs: {design: {media_type: text/markdown}}
      outputs: {change: {from: steps.apply.artifacts.patch, media_type: text/plain}}
initial: work
states:
  work:
    invoke:
      id: apply
      src: bruk.agent
      input:
        agent: implementer
        prompt: Implement
        artifacts:
          inputs: {plan: {from: inputs.artifacts.design, path: plan.md, media_type: text/markdown}}
          outputs:
            patch: {path: change, media_type: text/plain}
            private: {path: hidden, media_type: text/plain}
      onDone: {target: done}
  done: {type: final}
"#;

const OUTER: &str = r#"
id: outer
meta:
  bruk:
    artifacts:
      inputs: {plan: {media_type: text/markdown}}
      outputs: {report: {from: steps.work.artifacts.change, media_type: text/plain}}
initial: apply
states:
  apply:
    invoke:
      id: work
      src: composite/inner
      input:
        artifacts:
          inputs: {design: {from: inputs.artifacts.plan, media_type: text/markdown}}
      onDone: {target: done}
  done: {type: final}
"#;

fn fixture(dir: &Path, yaml: &str, script: Arc<Script>) -> (ProjectDatabase, Execution, Recording) {
    let repo = dir.join("repo");
    init_repo(&repo);
    let rec = Arc::new(Recorded::default());
    let agent = FakeModule {
        agent: Arc::new(ScriptedAgent {
            provider: "claude",
            capabilities: caps().with_prompt(
                factory_module_api::agent::PromptCapabilities::new()
                    .with_additional_directories(true),
            ),
            side_effects: WorkspaceSideEffects::default(),
            script,
            rec: rec.clone(),
            open_check: None,
        }),
    };
    let receiver = OtlpReceiver::default();
    let host = Arc::new(ModuleHost::start(
        receiver.attach(ModuleHostConfig::new(dir.join("modules"))),
        vec![Arc::new(agent), Arc::new(Check), Arc::new(Subscriber)],
    ));
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let capture = Capture {
        replies: true,
        prompts: true,
        tool_inputs: true,
        tool_outputs: true,
        transcript: true,
        native: true,
        ..Default::default()
    };
    host.telemetry.set_capture(capture);
    let traces = Grant {
        traces: true,
        metrics: false,
        capture,
    };
    host.direct_otlp(OtlpReceiver::TRACES, "", traces, None)
        .unwrap();
    host.set_module_enabled("local.subscriber", true).unwrap();
    let offer = host.exporter_offer("local.subscriber").unwrap().unwrap();
    host.approve_exporter(&offer, traces).unwrap();
    let recording = host.telemetry.record_with(
        "authorized",
        Grant {
            traces: true,
            metrics: true,
            capture,
        },
    );
    let launch = profile::Launch::isolated_dev(dir, Some("exchange")).unwrap();
    let profile = launch.profile().unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let project = db.register_project("repo", &repo, "main", "").unwrap();
    let mut request = module_request(
        &repo,
        vec![],
        profile.home().run_dir("run-module"),
        modules(&host),
    );
    request.project_id = project.id;
    request.workflow =
        WorkflowDef::parse_yaml("work", yaml, DefinitionOrigin::BuiltIn, "test.yaml").unwrap();
    let mut registry = Registry::default();
    registry
        .module(
            ModuleId::from_static("local.check"),
            &Check.descriptor(),
            &[Capability::AgentEnvironment],
        )
        .unwrap();
    let definitions = DefinitionBundle::new()
        .with_workflow("work", yaml)
        .with_composite("outer", OUTER)
        .with_composite("inner", INNER);
    request.catalog.charts = Catalog::load(None, &definitions, &[], registry.clone());
    let frozen = request.catalog.charts.freeze("work").unwrap();
    let launch = Launch {
        frozen,
        registry: registry.clone(),
        store: Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), project.id)),
        journal: None,
        input_keys: vec![],
        task: String::new(),
    };
    let (_control, rx) = spawn(request, launch);
    loop {
        let event = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        let diagnostic = format!("{event:?}");
        assert!(!diagnostic.contains("PRIVATE-"), "{diagnostic}");
        if let RunnerEvent::RunFinished { status, error, .. } = event {
            assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
            break;
        }
    }
    for start in lock(&rec.starts).iter() {
        assert!(start.additional_dirs.iter().all(|dir| !dir.exists()));
    }
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let journal = db
        .workflow_journal(project.id, "run-module")
        .unwrap()
        .unwrap();
    let session = journal.checkpoint().restore(&registry).unwrap();
    let bytes = serde_json::to_string(&recording.records()).unwrap();
    assert!(!bytes.contains("PRIVATE-"), "{bytes}");
    assert!(!bytes.contains("bruk-input-") && !bytes.contains("bruk-output-"));
    host.telemetry.shutdown_and_wait_for_tests();
    let mut received = BTreeMap::<_, String>::new();
    for post in receiver.requests.try_iter() {
        let bytes = String::from_utf8(post.bytes).unwrap();
        received.entry(post.url).or_default().push_str(&bytes);
    }
    assert_eq!(received.len(), 2);
    let spans = recording.spans();
    let visible_replies = spans
        .iter()
        .filter(|s| {
            matches!(s.operation, Operation::Prompt | Operation::Turn)
                && s.fields.content.reply.as_deref() == Some(VISIBLE_REPLY)
        })
        .count();
    for address in [OtlpReceiver::TRACES, MODULE] {
        let bytes = &received[address];
        for private in [
            "PRIVATE-",
            "bruk-input-",
            "bruk-output-",
            "bruk.checkpoint.v1",
            "bruk.event.v1",
        ] {
            assert!(
                !bytes.contains(private),
                "{address} received a protected value"
            );
        }
        assert!(bytes.contains("outcome"));
        assert_eq!(
            bytes.matches(VISIBLE_REPLY).count(),
            visible_replies,
            "{address}"
        );
        if spans
            .iter()
            .any(|s| s.fields.usage.as_ref().is_some_and(|u| u.output_tokens > 0))
        {
            assert!(
                bytes.contains("output_tokens"),
                "{address} lost allowed usage"
            );
        }
    }
    (db, session.execution, recording)
}

#[test]
fn private_reply_crosses_two_composites_and_file_operations_without_copying_the_version() {
    let temp = tempfile::tempdir().unwrap();
    let script: Arc<Script> = Arc::new(|turn| {
        let starts = lock(&turn.rec.starts);
        let request = starts.last().unwrap();
        if starts.len() == 1 {
            assert_eq!(request.sandbox_mode, SandboxMode::ReadOnly);
            assert!(request.additional_dirs.is_empty());
            turn.send(AgentEvent::message("PRIVATE-plan"));
            turn.send(AgentEvent::message("-PRIVATE-tail"));
        } else {
            assert_eq!(request.sandbox_mode, SandboxMode::WorkspaceWrite);
            let [inputs, outputs] = request.additional_dirs.as_slice() else {
                panic!("Expected private file areas")
            };
            assert!(
                !inputs.starts_with(&request.working_dir)
                    && !outputs.starts_with(&request.working_dir)
            );
            let copy = inputs.join("plan.md");
            assert_eq!(
                fs::read_to_string(&copy).unwrap(),
                "PRIVATE-plan-PRIVATE-tail"
            );
            fs::remove_file(&copy).unwrap();
            fs::write(copy, "edited").unwrap();
            fs::write(outputs.join("change"), "implemented").unwrap();
            fs::write(outputs.join("hidden"), "other").unwrap();
            turn.send(AgentEvent::message("completed"));
        }
        Ok(PromptOutcome::new(StopReason::EndTurn)
            .with_usage(UsageReport::new(UsageScope::Turn).with_output_tokens(23)))
    });
    let (db, run, recording) = fixture(
        temp.path(),
        r#"
id: work
initial: plan
states:
  plan:
    invoke:
      id: design
      src: bruk.agent
      input:
        agent: planner
        prompt: Plan
        artifacts: {outputs: {draft: {from: reply, media_type: text/markdown}}}
      onDone: {target: build}
  build:
    invoke:
      id: build
      src: composite/outer
      input:
        artifacts: {inputs: {plan: {from: steps.design.artifacts.draft, media_type: text/markdown}}}
      onDone: {target: check}
  check:
    invoke:
      id: verify
      src: module/local.check/check
      input:
        artifacts:
          inputs: {work: {from: steps.build.artifacts.report, path: result, media_type: text/plain}}
          outputs: {report: {path: receipt, media_type: text/plain}}
      onDone: {target: read}
  read:
    invoke:
      id: read
      src: bruk.shell
      input:
        artifacts:
          inputs: {check: {from: steps.verify.artifacts.report, path: receipt, media_type: text/plain}}
        command: 'cat "$BRUK_INPUT_DIR/receipt"'
      onDone: {target: done}
  done: {type: final}
"#,
        script,
    );
    let steps = &run.context()["steps"];
    let id = steps["design"]["artifacts"]["draft"].as_str().unwrap();
    let audit = String::from_utf8(db.audit_export("run-module").unwrap()).unwrap();
    let telemetry = serde_json::to_string(&recording.records()).unwrap();
    let plan = format!(
        "original:{id}:sha256:{}",
        factory_workflow_runtime::audit::sha256(b"PRIVATE-plan-PRIVATE-tail")
    );
    assert!(audit.contains(&plan) && !audit.contains("PRIVATE-"));
    for field in [plan.as_str(), "bruk.checkpoint.v1", "bruk.event.v1"] {
        assert!(!telemetry.contains(field));
    }
    assert_eq!(steps["design"]["output"], "");
    assert_eq!(steps["design"]["final_message"], "");
    assert_eq!(
        db.read_artifact(1, "run-module", id).unwrap(),
        b"PRIVATE-plan-PRIVATE-tail"
    );
    assert!(db.read_artifact(2, "run-module", id).is_err());
    assert!(db.read_artifact(1, "other", id).is_err());
    let apply = run
        .history()
        .iter()
        .find(|v| v.work.invoke_id == "apply")
        .unwrap();
    assert_eq!(apply.work.input["artifact_versions"]["plan"], id);
    let attempts = db.artifact_attempts(1, "run-module").unwrap();
    assert_eq!(attempts[3].invocation, "build/build/apply/work/work/apply");
    assert_eq!(
        attempts[3].scope.parent_attempt.as_ref(),
        Some(&attempts[2].attempt)
    );
    assert_eq!(
        attempts[2].scope.parent_attempt.as_ref(),
        Some(&attempts[1].attempt)
    );
    assert_eq!(attempts[3].scope.inputs.as_ref().unwrap()["plan"], id);
    assert_eq!(attempts[1].outputs["report"], attempts[3].outputs["patch"]);
    let VisitResult::Completed(result) = &apply.result else {
        panic!()
    };
    assert_eq!(
        steps["build"],
        json!({"artifacts":{"report":result["artifacts"]["patch"]}})
    );
    assert_eq!(steps["verify"]["answer"], "ok");
    assert_eq!(steps["read"]["stdout"], "verified");
    assert!(
        recording
            .spans()
            .iter()
            .any(|s| s.operation == Operation::Turn && s.fields.usage.is_some())
    );
}

#[test]
fn reply_capture_grant_excludes_partial_failed_retried_and_unsaved_artifact_replies() {
    for unavailable in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        if unavailable {
            let launch = profile::Launch::isolated_dev(temp.path(), Some("exchange")).unwrap();
            let path = launch.profile().unwrap().home().artifacts_dir();
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "blocked").unwrap();
        }
        let script: Arc<Script> = Arc::new(|turn| {
            match lock(&turn.rec.prompts).len() {
                1 => {
                    turn.send(AgentEvent::message("PRIVATE-partial"));
                    return Err(AgentError::other("connection lost: PRIVATE-partial"));
                }
                2 => {
                    turn.send(AgentEvent::message("PRIVATE-first"));
                    turn.send(AgentEvent::message("PRIVATE-last"));
                }
                3 => turn.send(AgentEvent::message(VISIBLE_REPLY)),
                _ => panic!("unexpected retry"),
            }
            Ok(PromptOutcome::new(StopReason::EndTurn))
        });
        let yaml = r#"
id: work
context: {count: 0}
initial: try
states:
  try:
    entry: {type: bruk.increment, params: {field: count}}
    invoke:
      id: draft
      src: bruk.agent
      input:
        prompt: Plan
        artifacts: {outputs: {plan: {from: reply, media_type: text/plain, max_bytes: 2}}}
      onError:
        - guard: {type: bruk.when, params: {expr: context.count == 1}}
          target: try
          reenter: true
        - target: ordinary
  ordinary:
    invoke:
      id: visible
      src: bruk.agent
      input: {prompt: Ordinary}
      onDone: {target: done}
  done: {type: final}
"#
        .replace(
            "max_bytes: 2",
            if unavailable {
                "max_bytes: 64"
            } else {
                "max_bytes: 2"
            },
        );
        let (_, run, recording) = fixture(temp.path(), &yaml, script);
        assert_eq!(run.history().len(), 3);
        assert!(matches!(run.history()[0].result, VisitResult::Failed(_)));
        let VisitResult::Failed(error) = &run.history()[1].result else {
            panic!()
        };
        assert!(
            error
                .to_string()
                .contains(if unavailable { "storage" } else { "size limit" }),
            "{error}"
        );
        let spans = recording.spans();
        for operation in [Operation::Prompt, Operation::Turn] {
            let replies = spans
                .iter()
                .filter(|s| s.operation == operation)
                .map(|s| s.fields.content.reply.as_deref())
                .collect::<Vec<_>>();
            assert_eq!(replies, [None, None, Some(VISIBLE_REPLY)], "{operation:?}");
        }
    }
}

#[test]
fn missing_and_corrupt_files_reject_a_composite_before_starting_its_child() {
    for corrupt in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let launch = profile::Launch::isolated_dev(temp.path(), Some("exchange")).unwrap();
        let storage = launch.profile().unwrap().home().artifacts_dir();
        drop(launch);
        let script: Arc<Script> = Arc::new(move |turn| {
            assert_eq!(lock(&turn.rec.starts).len(), 1, "the child must not start");
            let path = fs::read_dir(&storage)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            fs::remove_file(&path).unwrap();
            if corrupt {
                fs::write(path, "FAKE").unwrap();
            }
            Ok(PromptOutcome::new(StopReason::EndTurn))
        });
        let (_, run, _) = fixture(
            temp.path(),
            r#"
id: work
initial: write
states:
  write:
    invoke:
      id: write
      src: bruk.shell
      input:
        command: 'printf plan > "$BRUK_OUTPUT_DIR/plan"'
        artifacts: {outputs: {draft: {path: plan, media_type: text/markdown}}}
      onDone: {target: expire}
  expire:
    invoke: {id: expire, src: bruk.agent, input: {prompt: Test}, onDone: {target: build}}
  build:
    invoke:
      id: build
      src: composite/outer
      input:
        artifacts: {inputs: {plan: {from: steps.write.artifacts.draft, media_type: text/markdown}}}
      onError: {target: done}
  done: {type: final}
"#,
            script,
        );
        assert_eq!(run.history().len(), 3);
        let VisitResult::Failed(error) = &run.history()[2].result else {
            panic!()
        };
        assert_eq!(error["code"], "artifact_input");
    }
}
