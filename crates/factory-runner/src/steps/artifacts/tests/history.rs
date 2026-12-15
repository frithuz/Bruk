use super::*;
use factory_storage::ArtifactOutcome;
use factory_workflow_runtime::{
    execution::VisitResult,
    journal::{Phase, Store},
};
use factory_workflows::{GateAnswer, machine::Event};
use serde_json::{Value, json};

fn audit_events(db: &ProjectDatabase) -> Vec<Value> {
    let bytes = db.audit_export("run-tools").unwrap();
    let package: Value = serde_json::from_slice(&bytes).unwrap();
    package["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| {
            let record: Value = serde_json::from_str(record.as_str().unwrap()).unwrap();
            serde_json::from_str(record["event"].as_str().unwrap()).unwrap()
        })
        .collect()
}

const PARALLEL: &str = r#"
id: fix
initial: compare
states:
  compare:
    type: parallel
    states:
      a:
        initial: run
        states:
          run:
            invoke:
              id: left
              src: bruk.shell
              input:
                command: 'echo a > "$BRUK_OUTPUT_DIR/report"'
                writes: false
                artifacts: {outputs: {report: {path: report, media_type: text/plain}}}
              onDone:
                actions: [{type: bruk.assign, params: {field: saved, value: "{{ steps.left.artifacts.report }}"}}]
                target: done
          done: {type: final, entry: [{type: bruk.lane, params: {status: ok, value: a}}]}
      b:
        initial: run
        states:
          run:
            invoke:
              id: right
              src: bruk.shell
              input:
                command: 'echo b > "$BRUK_OUTPUT_DIR/report"'
                writes: false
                artifacts: {outputs: {report: {path: report, media_type: text/plain}}}
              onDone: {target: done}
          done: {type: final, entry: [{type: bruk.lane, params: {status: ok, value: b}}]}
    onDone:
      actions: [{type: bruk.join, params: {field: results, policy: pick}}]
      target: select
  select:
    invoke:
      id: choose
      src: bruk.shell
      input: {command: 'echo b'}
      onDone:
        actions: [{type: bruk.pick, params: {field: results}}]
        target: read
  read:
    invoke:
      id: inspect
      src: bruk.shell
      input:
        command: 'ls "$BRUK_INPUT_DIR"'
        artifacts:
          inputs:
            a: {from: steps.left.artifacts.report, path: a, media_type: text/plain, required: false}
            alias: {from: steps.left.artifacts.report, version: context.saved, path: alias, media_type: text/plain, required: false}
            b: {from: steps.right.artifacts.report, path: b, media_type: text/plain, required: false}
      onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn joining_keeps_the_selected_lane_only_and_retains_both_reports_after_restart() {
    for failed in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let yaml = if failed {
            PARALLEL
                .replace("status: ok, value: a", "status: failed, value: a")
                .replace("policy: pick", "policy: all")
                .replace("target: select", "target: read")
        } else {
            PARALLEL.into()
        };
        let (db, session) = run(temp.path(), &repo, &yaml);
        let attempts = db.artifact_attempts(1, "run-tools").unwrap();
        let versions = db.artifact_versions(1, "run-tools").unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(attempts.len(), 3);
        for attempt in &attempts[..2] {
            let lane = &attempt.scope.lanes[0];
            let version = versions
                .iter()
                .find(|v| v.attempt == attempt.attempt)
                .unwrap();
            assert_eq!(version.name, "report");
            assert!(
                version
                    .invocation
                    .starts_with(&format!("compare/{}/", lane.id))
            );
            assert_eq!(
                db.read_artifact(1, "run-tools", &version.version_id)
                    .unwrap(),
                format!("{}\n", lane.id).as_bytes()
            );
        }
        let steps = &session.execution.context()["steps"];
        assert!(steps["left"].get("artifacts").is_none());
        let inputs = attempts[2].scope.inputs.as_ref().unwrap();
        if failed {
            assert!(steps["right"].get("artifacts").is_none());
            assert!(inputs.is_empty());
            assert_eq!(steps["inspect"]["stdout"], "");
        } else {
            assert_eq!(inputs.len(), 1);
            assert_eq!(inputs["b"], steps["right"]["artifacts"]["report"]);
            assert_eq!(steps["inspect"]["stdout"], "b");
        }
    }
}

#[test]
fn saved_ids_cannot_bypass_lane_selection_before_or_after_a_restart() {
    use factory_workflows::chart::Document;
    let registry = Registry::default();
    let sibling = PARALLEL.replace(
        "command: 'echo b > \"$BRUK_OUTPUT_DIR/report\"'",
        "command: echo\n                env: {OTHER: \"{{ steps.left.artifacts.report }}\"}",
    );
    assert!(
        registry
            .compile(&Document::parse(&sibling).unwrap())
            .is_err()
    );
    let machine = registry
        .compile(&Document::parse(PARALLEL).unwrap())
        .unwrap();
    let mut run = machine.start("run", json!({}), 0).unwrap();
    for (actor, version) in [("left", "A"), ("right", "B")] {
        let work = run.pending().iter().find(|w| w.invoke_id == actor).unwrap();
        run.apply(Event::Completed(
            work.id.clone(),
            json!({"artifacts":{"report":version}}),
        ))
        .unwrap();
        run = machine.restore(&run.checkpoint()).unwrap();
        assert_eq!(run.context()["context"]["saved"], "A");
        for step in ["left", "right"] {
            assert!(run.context()["steps"][step].get("artifacts").is_none());
        }
    }
    let pick = run.pending()[0].id.clone();
    run.apply(Event::Completed(pick, json!({"output":"b"})))
        .unwrap();
    run = machine.restore(&run.checkpoint()).unwrap();
    assert_eq!(
        run.pending()[0].input["artifact_versions"],
        json!({"b":"B"})
    );
}

#[test]
fn cancellation_and_late_completion_leave_no_binding_for_a_withdrawn_lane() {
    let yaml = PARALLEL.replace(
        "    type: parallel",
        r#"    type: parallel
    always:
      guard: {type: bruk.lane_succeeded}
      actions: [{type: bruk.join, params: {field: results, policy: first}}]
      target: read"#,
    );
    let doc = factory_workflows::chart::Document::parse(&yaml).unwrap();
    let machine = Registry::default().compile(&doc).unwrap();
    let mut run = machine.start("run", json!({}), 0).unwrap();
    let left = run
        .pending()
        .iter()
        .find(|w| w.invoke_id == "left")
        .unwrap()
        .id
        .clone();
    let right = run
        .pending()
        .iter()
        .find(|w| w.invoke_id == "right")
        .unwrap()
        .id
        .clone();
    let done = |id, v| Event::Completed(id, json!({"artifacts":{"report":v}}));
    run.apply(done(right.clone(), "B")).unwrap();
    let mut run = machine.restore(&run.checkpoint()).unwrap();
    assert!(run.apply(done(left, "A")).is_err());
    assert!(run.apply(done(right, "B")).is_err());
    assert_eq!(
        run.pending()[0].input["artifact_versions"],
        json!({"b":"B"})
    );
}

#[test]
fn a_retry_omitting_a_report_cannot_inherit_it_on_either_route() {
    let source = r#"
id: fix
context: {round: 0}
initial: run
states:
  run:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: check
      src: bruk.shell
      input:
        env: {ROUND: "{{ context.round }}"}
        command: |
          if [ "$ROUND" = 1 ]; then
            echo first > "$BRUK_OUTPUT_DIR/report"
            exit 7
          fi
        artifacts:
          outputs: {report: {path: report, media_type: text/plain, required: true}}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code == 7}}
          target: run
          reenter: true
        - target: inspect
      onError: {target: inspect}
  inspect:
    invoke:
      id: read
      src: bruk.shell
      input:
        command: 'test ! -e "$BRUK_INPUT_DIR/report"'
        artifacts:
          inputs: {report: {path: report, from: steps.check.artifacts.report, media_type: text/plain, required: false}}
      onDone: {target: done}
  done: {type: final}
"#;
    for required in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let (db, session) = run(
            temp.path(),
            &repo,
            &source.replace("required: true", &format!("required: {required}")),
        );
        let attempts = db.artifact_attempts(1, "run-tools").unwrap();
        assert_eq!(attempts[0].exit_code, Some(7));
        assert_ne!(attempts[0].attempt, attempts[1].attempt);
        assert_eq!(
            attempts[1].outcome,
            if required {
                ArtifactOutcome::Failed
            } else {
                ArtifactOutcome::Completed
            }
        );
        assert!(attempts[1].outputs.is_empty());
        assert!(attempts[2].scope.inputs.as_ref().unwrap().is_empty());
        assert_eq!(attempts[2].exit_code, Some(0));
        assert_eq!(db.artifact_versions(1, "run-tools").unwrap().len(), 1);
        let evidence = audit_events(&db);
        let event = |index: usize, action: &str| {
            evidence
                .iter()
                .find(|e| {
                    e["action"] == action && e["fields"]["attempt"] == attempts[index].attempt
                })
                .unwrap()
        };
        let failed = event(0, "operation.result");
        assert_eq!(failed["fields"]["service"], "bruk.shell");
        assert_eq!(
            failed["fields"]["artifact_output_1"],
            format!(
                "original:{}:sha256:{}",
                attempts[0].outputs["report"],
                sha256(b"first\n")
            )
        );
        let check = event(0, "shell.result");
        assert_eq!(
            check["fields"]["operation_id"],
            failed["fields"]["operation_id"]
        );
        assert_eq!(check["fields"]["exit_code"], "7");
        assert_eq!(
            event(1, "operation.result")["fields"]["artifact_output_1"],
            "missing"
        );
        assert_eq!(
            event(2, "operation.dispatch")["fields"]["artifact_input_1"],
            "missing"
        );
        assert!(
            session.execution.context()["steps"]["check"]
                .get("artifacts")
                .is_none()
        );
    }
}

#[test]
fn held_gate_then_retry_step_and_two_slices_preserve_every_visit_and_pin() {
    let yaml = r#"
id: fix
context: {slice: 1, round: 0}
initial: draft
states:
  draft:
    invoke:
      id: plan
      src: bruk.shell
      input:
        command: 'echo plan > "$BRUK_OUTPUT_DIR/plan"'
        artifacts: {outputs: {plan: {path: plan, media_type: text/plain}}}
      onDone: {target: held}
  held:
    invoke:
      id: review
      src: bruk.gate
      onDone: {target: check}
  check:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: verify
      src: bruk.shell
      input:
        env: {SLICE: "{{ context.slice }}"}
        command: |
          grep -q plan "$BRUK_INPUT_DIR/plan" || exit 9
          if [ ! -e allow ]; then
            echo failed > "$BRUK_OUTPUT_DIR/report"
            exit 7
          fi
          echo "$SLICE" > "$BRUK_OUTPUT_DIR/report"
        artifacts:
          group: "{{ context.slice }}"
          inputs: {plan: {path: plan, from: steps.plan.artifacts.plan, media_type: text/plain}}
          outputs: {report: {path: report, media_type: text/plain}}
      onDone:
        - guard: {type: bruk.when, params: {expr: event.output.exit_code != 0}}
          target: failed
        - guard: {type: bruk.when, params: {expr: context.round == 1}}
          target: check
          reenter: true
        - guard: {type: bruk.when, params: {expr: context.slice == 1}}
          actions: [{type: bruk.increment, params: {field: slice}}]
          target: check
          reenter: true
        - target: done
  failed:
    invoke: {id: stop, src: bruk.fail, input: {message: retry}}
  done: {type: final}
"#;
    let dir = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(dir.path());
    let launch = profile::Launch::isolated_dev(dir.path(), Some("attempts")).unwrap();
    let profile = launch.profile().unwrap();
    let open = || ProjectDatabase::open_profile(profile).unwrap();
    let project = open()
        .register_project("repo", &repo, "main", "")
        .unwrap()
        .id;
    let saved = || {
        open()
            .workflow_journal(project, "run-tools")
            .unwrap()
            .unwrap()
    };
    let mut resume = None;
    let mut gate = None;
    for phase in [Phase::Paused, Phase::Failed, Phase::Completed] {
        let mut request = tool_only_request(&repo, yaml, profile.home().run_dir("run-tools"));
        request.project_id = project;
        request.use_isolated_worktrees = false;
        request.resume = resume.take();
        let launch = Launch {
            frozen: request
                .catalog
                .charts
                .freeze_document(&request.workflow)
                .unwrap(),
            registry: request.catalog.charts.registry.clone(),
            store: Arc::new(JournalStore::new(Arc::new(Mutex::new(open())), project)),
            journal: (phase != Phase::Paused).then(saved),
            input_keys: vec![],
            task: String::new(),
        };
        let (control, rx) = spawn(request, launch);
        loop {
            match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
                RunnerEvent::ApprovalRequested { gate_id, .. } => {
                    assert!(gate.replace(gate_id).is_none());
                    control.pause();
                }
                RunnerEvent::RunFailedAtStep { report } => resume = Some(report.resume),
                RunnerEvent::RunFinished { error, .. } => {
                    assert_eq!(saved().phase(), phase, "{error:?}");
                    break;
                }
                _ => (),
            }
        }
        if phase == Phase::Paused {
            let journal = saved()
                .answering(
                    gate.as_deref().unwrap(),
                    &GateAnswer::Approve { note: None },
                )
                .unwrap();
            JournalStore::new(Arc::new(Mutex::new(open())), project)
                .commit(&journal, &[])
                .unwrap();
        } else if phase == Phase::Failed {
            assert!(resume.is_some());
            fs::write(repo.join("allow"), "").unwrap();
        }
    }
    let db = open();
    let attempts = db.artifact_attempts(project, "run-tools").unwrap();
    let versions = db.artifact_versions(project, "run-tools").unwrap();
    assert_eq!((attempts.len(), versions.len()), (5, 5));
    let plan = &attempts[0].outputs["plan"];
    assert!(attempts[1].failed_step);
    assert_eq!(attempts[1].row, attempts[2].row);
    assert_eq!(attempts[1].exit_code, Some(7));
    assert_eq!(
        db.read_artifact(project, "run-tools", &attempts[1].outputs["report"])
            .unwrap(),
        b"failed\n"
    );
    assert_eq!(
        attempts[1..]
            .iter()
            .map(|a| a.scope.group.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["1", "1", "1", "2"]
    );
    let session = saved().checkpoint().restore(&Registry::default()).unwrap();
    assert_eq!(
        session
            .execution
            .history()
            .iter()
            .filter(|v| v.work.invoke_id == "verify")
            .count(),
        4
    );
    for (attempt, visit) in attempts[1..].iter().zip(
        session
            .execution
            .history()
            .iter()
            .filter(|v| v.work.invoke_id == "verify"),
    ) {
        assert_eq!(attempt.attempt, visit.work.id.attempt);
        assert_eq!(&attempt.scope.inputs.as_ref().unwrap()["plan"], plan);
        assert_eq!(&visit.work.input["artifact_versions"]["plan"], plan);
        let VisitResult::Completed(output) = &visit.result else {
            panic!("{visit:?}")
        };
        assert_eq!(output["artifacts"]["report"], attempt.outputs["report"]);
    }
    assert!(
        db.artifact_attempts(project + 1, "run-tools")
            .unwrap()
            .is_empty()
    );
    assert!(db.artifact_versions(project, "other").unwrap().is_empty());
}

#[test]
fn a_reopened_review_keeps_both_decisions_and_verifies_exact_versions_in_audit() {
    use crate::GateDecision;
    let yaml = r#"
id: fix
context: {round: 0}
initial: draft
states:
  draft:
    entry: {type: bruk.increment, params: {field: round}}
    invoke:
      id: draft
      src: bruk.shell
      input:
        env: {ROUND: "{{ context.round }}"}
        command: 'echo proposal-$ROUND > "$BRUK_OUTPUT_DIR/private-draft.txt"'
        artifacts: {outputs: {plan: {path: private-draft.txt, media_type: text/plain}}}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.gate
      input:
        artifacts:
          inputs: {proposal: {from: steps.draft.artifacts.plan, media_type: text/plain}}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: draft
        - target: done
  done: {type: final}
"#;
    let dir = tempfile::tempdir().unwrap();
    let (_, repo) = repo_with_origin(dir.path());
    let launch = profile::Launch::isolated_dev(dir.path(), Some("reviews")).unwrap();
    let profile = launch.profile().unwrap();
    let open = || ProjectDatabase::open_profile(profile).unwrap();
    let project = open()
        .register_project("repo", &repo, "main", "")
        .unwrap()
        .id;
    let saved = || {
        open()
            .workflow_journal(project, "run-tools")
            .unwrap()
            .unwrap()
    };
    let start = |journal| {
        let mut request = tool_only_request(&repo, yaml, profile.home().run_dir("run-tools"));
        request.project_id = project;
        request.use_isolated_worktrees = false;
        let launch = Launch {
            frozen: request
                .catalog
                .charts
                .freeze_document(&request.workflow)
                .unwrap(),
            registry: request.catalog.charts.registry.clone(),
            store: Arc::new(JournalStore::new(Arc::new(Mutex::new(open())), project)),
            journal,
            input_keys: vec![],
            task: String::new(),
        };
        spawn(request, launch)
    };
    let (control, rx) = start(None);
    let mut first = None;
    let mut second = None;
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            RunnerEvent::ApprovalRequested { gate_id, .. } if first.is_none() => {
                assert!(control.resolve_gate(
                    &gate_id,
                    GateDecision::RequestChanges {
                        note: Some("private feedback".into())
                    }
                ));
                first = Some(gate_id);
            }
            RunnerEvent::ApprovalRequested { gate_id, .. } => {
                second = Some(gate_id);
                control.pause();
            }
            RunnerEvent::RunFinished { status, error, .. } => {
                assert_eq!(status, RunExecutionState::Paused, "{error:?}");
                break;
            }
            _ => (),
        }
    }
    let first = first.unwrap();
    let second = second.unwrap();
    let versions = open().artifact_versions(project, "run-tools").unwrap();
    assert_eq!(versions.len(), 2);
    let file = profile.home().artifacts_dir().join(&versions[1].version_id);
    let approve = GateAnswer::Approve { note: None };
    assert!(saved().answering(&first, &approve).is_err());
    let held = saved().answering(&second, &approve).unwrap();
    fs::remove_file(&file).unwrap();
    let store = JournalStore::new(Arc::new(Mutex::new(open())), project);
    assert!(store.commit(&held, &[]).is_err());
    assert!(saved().checkpoint().host().gate_answers.is_empty());
    fs::write(&file, b"proposal-2\n").unwrap();

    let (control, rx) = start(Some(saved()));
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            RunnerEvent::ApprovalRequested { gate_id, .. } => {
                assert_eq!(gate_id, second);
                let approve = || GateDecision::Approve { note: None };
                assert!(!control.resolve_gate(&first, approve()));
                fs::write(&file, b"proposal-1\n").unwrap();
                assert!(!control.resolve_gate(&second, approve()));
                fs::remove_file(&file).unwrap();
                assert!(!control.resolve_gate(&second, approve()));
                fs::write(&file, b"proposal-2\n").unwrap();
                assert!(control.resolve_gate(&second, approve()));
                assert!(!control.resolve_gate(&second, approve()));
            }
            RunnerEvent::RunFinished { status, error, .. } => {
                assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
                break;
            }
            _ => (),
        }
    }
    fs::remove_dir_all(repo).unwrap();
    let attempts = open().artifact_attempts(project, "run-tools").unwrap();
    assert_eq!(attempts.len(), 4);
    let signed = audit_events(&open());
    assert_ne!(versions[0].sha256, versions[1].sha256);
    for excluded in ["proposal-", "private-draft.txt", "private feedback"] {
        assert!(!format!("{signed:?}").contains(excluded));
    }
    let decisions: Vec<_> = signed
        .iter()
        .filter(|e| e["action"] == "gate.answer")
        .collect();
    assert_eq!(decisions.len(), 2);
    assert!(
        !serde_json::to_string(&attempts)
            .unwrap()
            .contains("private feedback")
    );
    for (index, (id, choice)) in [(first, "request_changes"), (second, "approve")]
        .into_iter()
        .enumerate()
    {
        let attempt = &attempts[index * 2 + 1];
        let review = attempt.review.as_ref().unwrap();
        assert_eq!(review.gate_id, id);
        assert_eq!(review.choice.as_deref(), Some(choice));
        let version = &attempt.scope.inputs.as_ref().unwrap()["proposal"];
        assert_eq!(version, &versions[index].version_id);
        assert_eq!(
            open().read_artifact(project, "run-tools", version).unwrap(),
            format!("proposal-{}\n", index + 1).as_bytes()
        );
        let reference = format!("original:{version}:sha256:{}", versions[index].sha256);
        let decision = &decisions[index]["fields"];
        assert_eq!(decision["gate_id"], id);
        assert_eq!(decision["attempt"], attempt.attempt);
        assert_eq!(decision["choice"], choice);
        assert_eq!(decision["artifact_review_1"], reference);
        assert!(signed.iter().any(|e| e["action"] == "operation.dispatch"
            && e["fields"]["gate_id"] == id
            && e["fields"]["artifact_review_1"] == reference));
        assert!(signed.iter().any(|e| e["action"] == "operation.result"
            && e["fields"]["attempt"] == versions[index].attempt
            && e["fields"]["artifact_output_1"] == reference));
        let journal = saved();
        let visit = &journal.checkpoint().state().snapshot.history()[index * 2 + 1];
        let VisitResult::Completed(output) = &visit.result else {
            panic!()
        };
        assert_eq!(output["review_id"], attempt.attempt);
    }
    fs::remove_file(&file).unwrap();
    assert_eq!(audit_events(&open()), signed);
}
