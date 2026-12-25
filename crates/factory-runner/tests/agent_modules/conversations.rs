//! Conversational workflow steps through the real relay, provider module and ACP client.
use super::*;
use factory_runner::{
    RunHoldReport,
    chart::{Launch, resume_info, spawn, standalone_journal},
};
use factory_workflow_runtime::journal::{Journal, Store};

const INTERVIEW: &str = r#"
id: work
initial: plan
states:
  plan:
    invoke:
      id: planner
      src: bruk.agent
      input: {agent: worker, prompt: Make a plan, conversation: true}
      onDone: {target: done}
      onError: {target: done}
  done: {type: final}
"#;

fn request(f: &Fixture, source: &str) -> WorkflowRunRequest {
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    req.workflow =
        WorkflowDef::parse_yaml("work", source, DefinitionOrigin::BuiltIn, "work.yaml").unwrap();
    req
}

fn questions(turn: &FakeTurn, items: Value) {
    let server = turn.mcp_server("bruk").expect("conversation tools");
    let result = server.call("ask_questions", json!({"questions":items}));
    assert!(text_of(&result).contains("recorded"), "{result}");
}

fn interview(turn: &mut FakeTurn) -> FakeTurnEnd {
    let prompt = turn.prompt_text();
    if prompt == "Make a plan" {
        questions(
            turn,
            json!([{"question":"Scope?", "options":["Small","Large"]}]),
        );
        questions(turn, json!([{"question":"Deadline?"}]));
        turn.message("First round.");
    } else if prompt.contains("Small") && prompt.contains("Friday") {
        questions(turn, json!([{"question":"Which time zone?"}]));
        turn.message("Follow-up.");
    } else if prompt.contains("Eastern") {
        turn.message("Plan ready.");
    } else {
        return FakeTurnEnd::failing(-32603, "Unexpected prompt");
    }
    FakeTurnEnd::end_turn().with_usage(usage())
}

fn interrupt(req: &mut WorkflowRunRequest) -> String {
    let (handle, rx) = spawn_workflow_run(req.clone());
    let key = loop {
        match rx.recv_timeout(Duration::from_secs(15)).unwrap() {
            RunnerEvent::QuestionsRequested { id, questions, .. } => {
                assert_eq!(questions.len(), 2);
                assert_eq!(questions[0].options, ["Small", "Large"]);
                break id;
            }
            e @ (RunnerEvent::StepFinished { .. } | RunnerEvent::RunFinished { .. }) => {
                panic!("{e:?}")
            }
            _ => {}
        }
    };
    handle.interrupt();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let saved = standalone_journal(req).unwrap();
    saved.verify().unwrap();
    assert!(saved.waiting_for_answers());
    let host = saved.checkpoint().host();
    assert_eq!(host.usage.tokens, TOKENS);
    assert_eq!(host.questions().next().unwrap().1, key);
    assert!(
        saved.checkpoint().state().snapshot.history()[0]
            .ended_ms
            .is_none()
    );
    req.resume = Some(resume_info(host));
    key
}

#[derive(Default)]
struct Checkpoints {
    fail_answers: bool,
    last: Mutex<Option<Journal>>,
}

impl Store for Checkpoints {
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        journal.verify()?;
        if self.fail_answers
            && events.iter().any(|event| {
                matches!(
                    RunnerEvent::from_history_json(event),
                    Ok(RunnerEvent::AnswersSaved { .. })
                )
            })
        {
            return Err("disk full".into());
        }
        *lock(&self.last) = Some(journal.clone());
        Ok(())
    }
}

fn resume_with_store(
    req: WorkflowRunRequest,
    journal: Journal,
    store: Arc<Checkpoints>,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    let launch = Launch {
        frozen: journal.checkpoint().frozen().clone(),
        registry: req.catalog.charts.registry.clone(),
        journal: Some(journal),
        store,
        task: req.workflow.name.clone(),
        input_keys: vec![],
    };
    spawn(req, launch)
}

#[test]
fn answers_are_only_acknowledged_after_the_checkpoint_commits() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut req = request(&f, INTERVIEW);
    let key = interrupt(&mut req);
    let store = Arc::new(Checkpoints {
        fail_answers: true,
        ..Default::default()
    });
    let journal = standalone_journal(&req).unwrap();
    let answer = |control: &RunControlHandle, event: &RunnerEvent| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            assert_eq!(id, &key);
            assert!(control.answer_questions(id, vec!["Eastern".into(), "Today".into()]));
        }
    };
    let run = resume_with_store(req.clone(), journal, store.clone());
    let events = collect_events(run, answer);
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Interrupted);
    assert!(error.unwrap().contains("disk full"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RunnerEvent::AnswersSaved { .. }))
    );
    assert_eq!(f.fake().received("session/prompt").len(), 1);
    let saved = lock(&store.last).clone().unwrap();
    assert_eq!(saved.checkpoint().host().questions().next().unwrap().1, key);
    let run = resume_with_store(req, saved, Arc::default());
    let events = collect_events(run, answer);
    assert_eq!(run_status(&events), (RunExecutionState::Succeeded, None));
    let mut receipts = 0;
    for event in events {
        match event {
            RunnerEvent::AnswersSaved { id, .. } => {
                assert_eq!(id, key);
                receipts += 1;
            }
            RunnerEvent::StepStarted { .. } => assert_eq!(receipts, 1),
            _ => {}
        }
    }
    assert_eq!(receipts, 1);
    assert_eq!(f.fake().received("session/prompt").len(), 2);
}

#[test]
fn restart_batch_follow_up_and_complete_without_replay() {
    for (agent, method) in [
        (BuiltinAgent::Codex, "session/resume"),
        (BuiltinAgent::Claude, "session/load"),
    ] {
        let mut fake = agent.fake().starting_mcp_servers();
        if method == "session/load" {
            fake = fake.with_capabilities(json!({"sessionCapabilities":{"resume":null}}));
        }
        let clock = FakeClock::new();
        let f = fixture_on(agent, fake.on_prompt(interview), Some(clock.clone()));
        let mut req = request(&f, INTERVIEW);
        req.step_timeout = Some(Duration::from_secs(5));
        let key = interrupt(&mut req);
        let mut rounds = 0;
        let events = run_with(req, |handle, event| {
            if let RunnerEvent::QuestionsRequested { id, questions, .. } = event {
                rounds += 1;
                assert_eq!(f.fake().received("session/close").len(), rounds);
                clock.advance(Duration::from_secs(3600));
                assert!(!handle.resolve_gate(id, GateDecision::Approve { note: None }));
                let answers = if rounds == 1 {
                    assert_eq!(id, &key);
                    assert_eq!(questions[1].question, "Deadline?");
                    assert!(!handle.answer_questions(id, vec!["only one".into()]));
                    vec!["Small".into(), "Friday".into()]
                } else {
                    assert_ne!(id, &key);
                    assert!(!handle.answer_questions(&key, vec!["Small".into(), "Friday".into()]));
                    vec!["Eastern".into()]
                };
                assert!(handle.answer_questions(id, answers.clone()));
                assert!(!handle.answer_questions(id, answers));
            }
        });
        assert_eq!(rounds, 2, "{events:?}");
        assert_eq!(run_status(&events), (RunExecutionState::Succeeded, None));
        assert_eq!(reply(&events), "Follow-up.Plan ready.");
        assert_eq!(step_finished(&events).tokens, 3 * TOKENS);
        assert_eq!(step_finished(&events).output, "Plan ready.");
        assert!(
            matches!(events.last(), Some(RunnerEvent::RunFinished {total_tokens,..}) if *total_tokens == 3 * TOKENS)
        );
        assert_eq!(f.fake().received("session/new").len(), 1);
        assert_eq!(f.fake().received(method).len(), 2);
        let prompts = f.fake().received("session/prompt");
        assert_eq!(prompts.len(), 3);
        assert!(
            prompts
                .iter()
                .all(|p| p["sessionId"] == prompts[0]["sessionId"])
        );
        let starts = f.module.starts();
        assert!(starts.iter().all(|s| s.working_dir == starts[0].working_dir
            && s.sandbox_mode == starts[0].sandbox_mode
            && !s.replay_history));
    }
}

#[test]
fn missing_session_ends_run_even_with_an_error_handler() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut req = request(&f, INTERVIEW);
    interrupt(&mut req);
    let lost = fixture(agent, agent.fake().starting_mcp_servers());
    req.agent_modules = lost.request(req.default_sandbox).agent_modules;
    let events = run_with(req.clone(), |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
        }
    });
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Failed, "{events:?}");
    assert!(error.unwrap().contains("Start a new workflow run"));
    assert!(lost.fake().received("session/new").is_empty());
    assert!(lost.fake().received("session/prompt").is_empty());
    assert!(standalone_journal(&req).is_none());
}

#[test]
fn stop_rejects_late_answers() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let events = run_with(request(&f, INTERVIEW), |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            handle.stop();
            assert!(!handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
        }
    });
    assert_eq!(run_status(&events).0, RunExecutionState::Stopped);
    assert_eq!(f.fake().received("session/prompt").len(), 1);
}

#[test]
fn revision_returns_to_the_planner_then_repeats_review_until_approved() {
    let agent = BuiltinAgent::Codex;
    let fake = agent.fake().starting_mcp_servers().on_prompt(|turn| {
        let prompt = turn.prompt_text();
        if prompt == "Make a plan" {
            turn.message("Plan one");
        } else if prompt.contains("Add dates") {
            turn.message("Plan two");
        } else if prompt.starts_with("Critique") {
            assert!(turn.mcp_server("bruk").is_none());
            turn.message(&format!("Checked {prompt}"));
        } else {
            return FakeTurnEnd::failing(-32603, "Unexpected prompt");
        }
        FakeTurnEnd::end_turn().with_usage(usage())
    });
    let f = fixture(agent, fake);
    let review = INTERVIEW
        .replace("onDone: {target: done}", "onDone: {target: critique}")
        .replace(
            "  done: {type: final}",
            r#"
  critique:
    invoke:
      id: reviewer
      src: bruk.agent
      input: {prompt: "Critique {{ steps.planner.output }}"}
      onDone: {target: review}
  review:
    invoke:
      id: review
      src: bruk.gate
      input: {revise: planner, prompt: "{{ steps.planner.output }} / {{ steps.reviewer.output }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: plan
        - target: done
  done: {type: final}
"#,
        );
    let mut count = 0;
    let events = run_with(request(&f, &review), |handle, event| {
        if let RunnerEvent::ApprovalRequested {
            gate_id, prompt, ..
        } = event
        {
            count += 1;
            assert!(!handle.answer_questions(gate_id, vec!["approve".into()]));
            let decision = if count == 1 {
                assert_eq!(prompt, "Plan one / Checked Critique Plan one");
                GateDecision::RequestChanges {
                    note: Some("Add dates".into()),
                }
            } else {
                assert_eq!(prompt, "Plan two / Checked Critique Plan two");
                GateDecision::Approve { note: None }
            };
            assert!(handle.resolve_gate(gate_id, decision));
        }
    });
    assert_eq!(count, 2, "{events:?}");
    assert_eq!(run_status(&events), (RunExecutionState::Succeeded, None));
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 4);
    assert_eq!(prompts[0]["sessionId"], prompts[2]["sessionId"]);
    assert_ne!(prompts[1]["sessionId"], prompts[3]["sessionId"]);
    assert_eq!(f.fake().received("session/new").len(), 3);
}

fn parallel_request(f: &Fixture) -> WorkflowRunRequest {
    let lane = |name: &str| {
        json!({"initial":"ask","states":{
            "ask":{"invoke":{"id":name,"src":"bruk.agent","input":{"prompt":name,"conversation":true},"onDone":{"target":"done"}}},
            "done":{"type":"final","entry":[{"type":"bruk.lane","params":{"status":"ok","value":"{{ event.output }}"}}]}
        }})
    };
    let machine = json!({"id":"work","initial":"reviews","states":{
        "reviews":{"type":"parallel","states":{"alpha":lane("alpha"),"beta":lane("beta")},"onDone":{"target":"apply","actions":[{"type":"bruk.join","params":{"field":"reviews"}}]}},
        "apply":{"invoke":{"id":"apply","src":"bruk.merge","input":{"block":"reviews","lanes":"{{ context.reviews.kept }}"},"onDone":{"target":"done"}}},
        "done":{"type":"final"}
    }});
    let mut req = request(f, &machine.to_string());
    req.default_sandbox = ProjectSandboxMode::ReadOnly;
    req.parallel_steps = 1;
    req.use_isolated_worktrees = true;
    req
}

#[test]
fn a_parallel_hold_stops_taking_answers_on_the_old_handle() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(|turn| {
            if turn.prompt_text() == "beta" {
                return FakeTurnEnd::failing(-32000, "Authentication required");
            }
            questions(turn, json!([{"question":"When?"}]));
            FakeTurnEnd::end_turn()
        }),
    );
    let req = parallel_request(&f);
    let mut round = None;
    let events = run_with(req.clone(), |control, event| match event {
        RunnerEvent::QuestionsRequested { id, .. } => round = Some(id.clone()),
        RunnerEvent::RunHeld { .. } => {
            assert!(!control.answer_questions(round.as_ref().unwrap(), vec!["Today".into()]));
        }
        RunnerEvent::AnswersSaved { .. } => panic!("no answer was committed"),
        _ => {}
    });
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunnerEvent::RunHeld { .. }))
    );
    let journal = standalone_journal(&req).unwrap();
    assert_eq!(
        journal.checkpoint().host().questions().next().unwrap().1,
        round.unwrap()
    );
}

#[test]
fn parallel_interviews_share_one_slot_but_never_share_sessions() {
    let agent = BuiltinAgent::Codex;
    let fake = agent.fake().starting_mcp_servers().on_prompt(|turn| {
        let prompt = turn.prompt_text();
        if matches!(prompt.as_str(), "alpha" | "beta") {
            questions(turn, json!([{"question":prompt}]));
        } else {
            turn.message("Ready");
        }
        FakeTurnEnd::end_turn()
    });
    let f = fixture(agent, fake);
    let req = parallel_request(&f);
    let mut waits = Vec::new();
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, questions, .. } = event {
            waits.push((id.clone(), questions[0].question.clone()));
            if waits.len() == 2 {
                assert_ne!(waits[0].0, waits[1].0);
                for (id, name) in waits.iter().rev() {
                    assert!(handle.answer_questions(id, vec![format!("answer for {name}")]));
                }
            }
        }
    });
    assert_eq!(
        run_status(&events),
        (RunExecutionState::Succeeded, None),
        "{events:?}"
    );
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 4);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
    for (index, (_, name)) in waits.iter().enumerate() {
        let reply = prompts[2..]
            .iter()
            .find(|p| p["sessionId"] == prompts[index]["sessionId"])
            .unwrap();
        assert!(reply.to_string().contains(&format!("answer for {name}")));
    }
}

#[test]
fn normal_reentry_starts_a_fresh_session() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(|turn| {
            assert_eq!(turn.prompt_text(), "Make a plan");
            turn.message("Plan");
            FakeTurnEnd::end_turn()
        }),
    );
    let source = INTERVIEW
        .replace("onDone: {target: done}", "onDone: {target: review}")
        .replace(
            "  done: {type: final}",
            r#"
  review:
    invoke:
      id: review
      src: bruk.gate
      input: {prompt: "Review {{ steps.planner.output }}"}
      onDone:
        - guard: {type: bruk.when, params: {expr: "event.output.choice == 'request_changes'"}}
          target: plan
        - target: done
  done: {type: final}
"#,
        );
    let mut reviews = 0;
    let events = run_with(request(&f, &source), |handle, event| {
        if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
            reviews += 1;
            assert!(handle.resolve_gate(
                gate_id,
                if reviews == 1 {
                    GateDecision::RequestChanges {
                        note: Some("Start over".into()),
                    }
                } else {
                    GateDecision::Approve { note: None }
                }
            ));
        }
    });
    assert_eq!(run_status(&events), (RunExecutionState::Succeeded, None));
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 2);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
}

#[test]
fn changed_access_cannot_reopen_a_conversation() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut req = request(&f, INTERVIEW);
    interrupt(&mut req);
    req.default_sandbox = ProjectSandboxMode::ReadOnly;
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
        }
    });
    assert_eq!(
        run_status(&events).0,
        RunExecutionState::Failed,
        "{events:?}"
    );
    assert_eq!(f.fake().received("session/prompt").len(), 1);
}

/// A pinned agent's reply waits for its version too: once the alias has moved on and Claude no
/// longer offers Opus 5.5, reopening the conversation holds the run, and the reply isn't sent to
/// another model.
#[test]
fn a_conversation_whose_pinned_version_is_gone_holds_the_run_before_its_reply() {
    use version_pins::{PIN, add_agent, names_the_version, options};

    let agent = BuiltinAgent::Claude;
    let fake = agent
        .fake()
        .starting_mcp_servers()
        .with_config_options(options(&[("opus", "Opus 5.6"), (PIN, "Opus 5.5")]))
        .on_prompt(interview);
    let f = fixture(agent, fake);
    add_agent(&f, "pinned", PIN);
    let mut req = request(&f, &INTERVIEW.replace("agent: worker", "agent: pinned"));
    interrupt(&mut req);
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 1);
    let session = prompts[0]["sessionId"].as_str().unwrap();
    assert_eq!(f.fake().session_option(session, "model"), Some(json!(PIN)));

    let _ = f
        .fake()
        .clone()
        .with_config_options(options(&[("opus", "Opus 5.6")]));
    let mut answered = false;
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event
            && !answered
        {
            answered = true;
            assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
        } else if matches!(event, RunnerEvent::QuestionsRequested { .. }) {
            handle.stop();
        }
    });
    assert!(answered, "{events:?}");
    let held = events.iter().find_map(|event| match event {
        RunnerEvent::RunHeld { report } => Some(report.hold.cause.clone()),
        _ => None,
    });
    assert_eq!(
        (
            f.fake().received("session/prompt").len(),
            run_status(&events).0,
            held.as_deref().is_some_and(names_the_version),
        ),
        (1, RunExecutionState::Frozen, true),
        "(prompts sent, run state, hold names the version): {held:?}"
    );
}

/// A reply isn't lost when its session can't be set up for now, here as the agent is out of quota
/// or signed out when Bruk asks for the pinned version. The run waits with the reply and the other
/// lane's question, and Resume sends the reply once, in the same session.
#[test]
fn a_reply_waits_while_its_session_cant_be_set_up_and_is_then_sent_once() {
    reply_waits_for("You've reached your usage limit", -32603, false);
    reply_waits_for("Authentication required", -32000, true);
}

fn reply_waits_for(error: &str, code: i32, needs_sign_in: bool) {
    use version_pins::{PIN, options};

    let agent = BuiltinAgent::Claude;
    let fake = agent
        .fake()
        .starting_mcp_servers()
        .with_config_options(options(&[("opus", "Opus 5.6"), (PIN, "Opus 5.5")]))
        .on_prompt(|turn| {
            let prompt = turn.prompt_text();
            if matches!(prompt.as_str(), "alpha" | "beta") {
                questions(turn, json!([{"question":prompt}]));
            } else {
                turn.message("Ready");
            }
            FakeTurnEnd::end_turn()
        });
    let f = fixture(agent, fake);
    let mut req = parallel_request(&f);
    req.model_override = Some(PIN.to_owned());
    let mut waiting = BTreeMap::new();
    let events = run_with(req.clone(), |control, event| {
        if let RunnerEvent::QuestionsRequested { id, questions, .. } = event {
            waiting.insert(questions[0].question.clone(), id.clone());
            if waiting.len() == 2 {
                f.fake().fail_option("model", code, error);
                assert!(control.answer_questions(&waiting["alpha"], vec!["To alpha".into()]));
            }
        }
    });
    let state = if needs_sign_in {
        RunExecutionState::NeedsSignIn
    } else {
        RunExecutionState::Frozen
    };
    assert_eq!(run_status(&events).0, state, "{events:#?}");
    let held = held_report(&events);
    assert!(held.hold.cause.contains(error), "{}", held.hold.cause);
    // Held before the step, which Bruk checks the agent again for when it's signed out.
    assert_eq!(held.needs_sign_in(), needs_sign_in);
    assert!(!held.signed_out);
    assert_eq!(f.fake().received("session/prompt").len(), 2);

    f.fake().allow_option("model");
    req.resume = held.resume;
    let mut asked = Vec::new();
    let events = run_with(req, |control, event| {
        if let RunnerEvent::QuestionsRequested { id, questions, .. } = event {
            asked.push(questions[0].question.clone());
            assert!(control.answer_questions(id, vec!["To beta".into()]));
        }
    });
    assert_eq!(
        run_status(&events),
        (RunExecutionState::Succeeded, None),
        "{events:#?}"
    );
    assert_eq!(asked, ["beta"]);
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 4);
    for name in ["alpha", "beta"] {
        let sessions = |text: &str| {
            prompts
                .iter()
                .filter(|p| p["prompt"].to_string().contains(text))
                .map(|p| p["sessionId"].clone())
                .collect::<Vec<_>>()
        };
        let replied = sessions(&format!("To {name}"));
        assert_eq!(replied.len(), 1, "{prompts:#?}");
        assert_eq!(sessions(&format!("\"{name}\"")), replied);
    }
    assert_eq!(f.fake().received("session/new").len(), 2);
}

fn held_report(events: &[RunnerEvent]) -> RunHoldReport {
    let held = events.iter().find_map(|event| match event {
        RunnerEvent::RunHeld { report } => Some((**report).clone()),
        _ => None,
    });
    held.unwrap_or_else(|| panic!("the run isn't held: {events:#?}"))
}

/// Gives `req` the accounts its run saved, all of them usable, as Bruk does when a run goes on.
fn reopen_accounts(req: &mut WorkflowRunRequest) {
    let saved = standalone_journal(req).unwrap();
    let accounts = saved.checkpoint().host().accounts.clone();
    req.access = factory_runner::RunAccess::bound(accounts.expect("the run saved its accounts"));
}

/// Bruk checks the account once more just before it sends a reply. When that refuses it, the
/// session has reopened but the agent has nothing yet, so the run waits with the reply, for the
/// reason Bruk's settings give, and Resume sends it once.
#[test]
fn a_reply_refused_just_before_its_sent_waits_and_is_then_sent_once() {
    use factory_runner::{AgentHold, RunAccess};
    use factory_workflows::{
        StepAgent,
        run_accounts::{RunAccount, RunAccounts},
    };

    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut req = request(&f, INTERVIEW);
    let provider = req.default_provider.clone();
    let step_agent = StepAgent {
        provider: provider.clone(),
        model: None,
    };
    req.access = RunAccess::bound(RunAccounts {
        automatic: false,
        default_provider: provider.clone(),
        model_override: None,
        agent_defaults: Default::default(),
        agents: vec![step_agent.clone()],
        original: [(
            provider.clone(),
            RunAccount {
                id: provider.as_str().to_owned(),
                name: "Work".into(),
            },
        )]
        .into(),
        changes: vec![],
        dispatches: vec![],
    });
    interrupt(&mut req);
    reopen_accounts(&mut req);

    // The account goes while the session reopens, once Bruk has looked at it for that.
    let refusal = AgentHold {
        needs_sign_in: true,
        cause: "Codex isn't signed in".to_owned(),
    };
    f.fake().hold_opens();
    let (reopening, events) = std::thread::scope(|scope| {
        let reopening = scope.spawn(|| {
            let reopening = f
                .fake()
                .wait_for("session/resume", 1, Duration::from_secs(30));
            req.access
                .set([(step_agent.clone(), refusal.clone())].into());
            f.fake().release_opens();
            reopening
        });
        let events = run_with(req.clone(), |handle, event| {
            if let RunnerEvent::QuestionsRequested { id, .. } = event {
                assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
            }
        });
        (reopening.join().unwrap(), events)
    });
    assert!(reopening, "the session didn't start to reopen: {events:#?}");
    assert_eq!(
        run_status(&events).0,
        RunExecutionState::NeedsSignIn,
        "{events:#?}"
    );
    let held = held_report(&events);
    assert_eq!(held.hold, refusal);
    assert_eq!(f.fake().received("session/resume").len(), 1);
    assert_eq!(f.fake().received("session/prompt").len(), 1);

    reopen_accounts(&mut req);
    req.resume = held.resume;
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, questions, .. } = event {
            assert_eq!(questions[0].question, "Which time zone?");
            assert!(handle.answer_questions(id, vec!["Eastern".into()]));
        }
    });
    assert_eq!(
        run_status(&events),
        (RunExecutionState::Succeeded, None),
        "{events:#?}"
    );
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 3);
    assert!(prompts[1]["prompt"].to_string().contains("Friday"));
    assert!(
        prompts
            .iter()
            .all(|p| p["sessionId"] == prompts[0]["sessionId"])
    );
}

/// The file an agent's module locks to check that its login is still the account's.
fn identity_lock(dir: &Path) -> PathBuf {
    fn find(dir: &Path) -> Option<PathBuf> {
        fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            if path.ends_with(".bruk-identity.lock") {
                return Some(path);
            }
            entry.file_type().ok()?.is_dir().then(|| find(&path))?
        })
    }
    find(dir).unwrap_or_else(|| panic!("no login was checked in {}", dir.display()))
}

/// An agent's module checks the login once more just before it sends a prompt. When that fails, the
/// session has reopened but the agent has nothing yet, so the run waits with the reply, and Resume
/// sends it once.
#[test]
fn a_reply_whose_login_cant_be_verified_as_its_sent_waits_and_is_then_sent_once() {
    for agent in [BuiltinAgent::Claude, BuiltinAgent::Codex] {
        let f = fixture(
            agent,
            agent.fake().starting_mcp_servers().on_prompt(interview),
        );
        let mut req = request(&f, INTERVIEW);
        interrupt(&mut req);
        let login = identity_lock(&f.repo.parent().unwrap().join("modules"));

        // The login stops being readable while the session reopens.
        f.fake().hold_opens();
        let events = std::thread::scope(|scope| {
            scope.spawn(|| {
                let reopening = f
                    .fake()
                    .wait_for("session/resume", 1, Duration::from_secs(30));
                fs::remove_file(&login).unwrap();
                fs::create_dir(&login).unwrap();
                f.fake().release_opens();
                assert!(reopening, "the session didn't start to reopen");
            });
            run_with(req.clone(), |handle, event| {
                if let RunnerEvent::QuestionsRequested { id, .. } = event {
                    assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
                }
            })
        });
        assert_eq!(
            run_status(&events).0,
            RunExecutionState::NeedsSignIn,
            "{agent} {events:#?}"
        );
        let held = held_report(&events);
        assert!(
            held.hold.cause.contains("couldn't verify the selected"),
            "{agent} {}",
            held.hold.cause
        );
        assert_eq!(f.fake().received("session/prompt").len(), 1, "{agent}");

        fs::remove_dir(&login).unwrap();
        req.resume = held.resume;
        let events = run_with(req, |handle, event| {
            if let RunnerEvent::QuestionsRequested { id, .. } = event {
                assert!(handle.answer_questions(id, vec!["Eastern".into()]));
            }
        });
        assert_eq!(
            run_status(&events),
            (RunExecutionState::Succeeded, None),
            "{agent} {events:#?}"
        );
        let prompts = f.fake().received("session/prompt");
        assert_eq!(prompts.len(), 3, "{agent}");
        assert!(prompts[1]["prompt"].to_string().contains("Friday"));
        assert!(
            prompts
                .iter()
                .all(|p| p["sessionId"] == prompts[0]["sessionId"]),
            "{agent}"
        );
    }
}

/// An agent that says it's signed out once it has the reply may have worked on it, so the reply is
/// never sent again: the run ends rather than waiting.
#[test]
fn a_reply_the_agent_got_before_it_was_signed_out_is_never_sent_again() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(|turn| {
            if turn.prompt_text().contains("Friday") {
                return FakeTurnEnd::failing(-32000, "Authentication required");
            }
            interview(turn)
        }),
    );
    let mut req = request(&f, INTERVIEW);
    interrupt(&mut req);
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            assert!(handle.answer_questions(id, vec!["Small".into(), "Friday".into()]));
        }
    });
    assert_eq!(
        run_status(&events).0,
        RunExecutionState::Failed,
        "{events:#?}"
    );
    assert_eq!(f.fake().received("session/prompt").len(), 2);
}

#[test]
fn changed_mcp_destinations_and_missing_required_servers_end_the_conversation() {
    for (server, child) in [
        (json!({"command":"${MCP_DEST}"}), false),
        (json!({"url":"https://${MCP_DEST}/mcp"}), false),
        (json!({"command":"helper", "args":["${MCP_DEST}"]}), true),
        (Value::Null, false),
    ] {
        let agent = BuiltinAgent::Codex;
        let f = fixture(
            agent,
            agent.fake().starting_mcp_servers().on_prompt(interview),
        );
        let config = f.repo.join(".agents/mcp_config.json");
        if !server.is_null() {
            fs::write(&config, json!({"mcpServers":{"docs":server}}).to_string()).unwrap();
        }
        let owner = if child {
            // Only the child gets docs in read-only mode.
            fs::write(
                f.repo.join(BRUK_CONFIG_DIR).join("agents/helper.md"),
                "---\nname: Helper\ndescription: Helps.\nmcp: [docs]\n---\nHelp.",
            )
            .unwrap();
            "lead"
        } else {
            "lister"
        };
        let mut req = request(&f, &INTERVIEW.replace("worker", owner));
        req.default_sandbox = ProjectSandboxMode::ReadOnly;
        req.project_env
            .insert("MCP_DEST".into(), "first.example".into());
        interrupt(&mut req);
        if server.is_null() {
            fs::remove_file(config).unwrap();
        } else {
            req.project_env
                .insert("MCP_DEST".into(), "second.example".into());
        }
        let events = run_with(req, |control, event| {
            if let RunnerEvent::QuestionsRequested { id, .. } = event {
                assert!(control.answer_questions(id, vec!["Eastern".into(), "Today".into()]));
            }
        });
        let (status, error) = run_status(&events);
        assert_eq!(status, RunExecutionState::Failed, "{server}: {events:?}");
        assert!(error.unwrap().contains("Start a new workflow run"));
        assert_eq!(f.module.starts().len(), 1);
        assert_eq!(f.fake().received("session/prompt").len(), 1);
    }
}

#[test]
fn a_read_only_conversation_cannot_use_a_per_turn_checkout() {
    let agent = BuiltinAgent::Antigravity;
    let f = fixture(agent, agent.fake().starting_mcp_servers());
    let mut req = request(&f, INTERVIEW);
    req.default_sandbox = ProjectSandboxMode::ReadOnly;
    let events = run(req);
    let finished = step_finished(&events);
    assert_eq!(finished.status, RunStepStatus::Failed);
    assert!(
        finished.output.contains("unshared worktree"),
        "{finished:?}"
    );
    assert!(f.module.starts().is_empty());
    assert!(f.fake().received("session/prompt").is_empty());
}

#[test]
fn a_read_only_conversation_can_reopen_in_its_dedicated_worktree() {
    let agent = BuiltinAgent::Antigravity;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut req = request(&f, INTERVIEW);
    req.default_sandbox = ProjectSandboxMode::ReadOnly;
    req.use_isolated_worktrees = true;
    let events = run_with(req, |handle, event| {
        if let RunnerEvent::QuestionsRequested { id, .. } = event {
            assert!(handle.answer_questions(id, vec!["Eastern".into(), "Today".into()]));
        }
    });
    assert_eq!(
        step_finished(&events).status,
        RunStepStatus::Done,
        "{events:?}"
    );
    let starts = f.module.starts();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0].working_dir, f.repo);
    assert_eq!(starts[0].working_dir, starts[1].working_dir);
}

#[test]
fn two_runs_cannot_answer_each_others_questions() {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(interview),
    );
    let mut first = request(&f, INTERVIEW);
    let mut second = first.clone();
    second.run_id = "another-run".into();
    second.run_number += 1;
    let first_key = interrupt(&mut first);
    let second_key = interrupt(&mut second);
    assert_ne!(first_key, second_key);
    for (req, own, other) in [
        (second, &second_key, &first_key),
        (first, &first_key, &second_key),
    ] {
        let events = run_with(req, |control, event| {
            if let RunnerEvent::QuestionsRequested { id, .. } = event {
                assert_eq!(id, own);
                let answers = vec!["Eastern".into(), "today".into()];
                assert!(!control.answer_questions(other, answers.clone()));
                assert!(control.answer_questions(own, answers));
            }
        });
        assert_eq!(run_status(&events), (RunExecutionState::Succeeded, None));
    }
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 4);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
    assert_eq!(prompts[0]["sessionId"], prompts[3]["sessionId"]);
    assert_eq!(prompts[1]["sessionId"], prompts[2]["sessionId"]);
}

#[test]
fn a_conversation_requires_question_tools_and_reopen_support_before_prompting() {
    for denial in [
        Some("mcp__bruk"),
        Some("mcp__*"),
        Some("mcp__bruk__ask_questions"),
        None,
    ] {
        let agent = BuiltinAgent::Claude;
        let mut fake = agent.fake().starting_mcp_servers();
        if denial.is_none() {
            fake = fake.with_capabilities(
                json!({"loadSession":false,"sessionCapabilities":{"resume":null}}),
            );
        }
        let f = fixture(agent, fake);
        if let Some(rule) = denial {
            fs::create_dir_all(f.repo.join(".claude")).unwrap();
            fs::write(
                f.repo.join(".claude/settings.json"),
                json!({"permissions":{"deny":[rule]}}).to_string(),
            )
            .unwrap();
        }
        let events = run(request(&f, INTERVIEW));
        let finished = step_finished(&events);
        assert_eq!(
            finished.status,
            RunStepStatus::Failed,
            "{denial:?} {events:?}"
        );
        let reason = if denial.is_some() {
            "ask_questions"
        } else {
            "reopening"
        };
        assert!(finished.output.contains(reason), "{finished:?}");
        assert!(f.fake().received("session/prompt").is_empty());
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, RunnerEvent::QuestionsRequested { .. }))
        );
    }
}

#[test]
fn a_reopened_turn_error_runs_the_error_handler_without_resending() {
    let private_reply = INTERVIEW.replace(
        "conversation: true",
        "conversation: true, artifacts: {outputs: {plan: {from: reply, media_type: text/plain}}}",
    );
    for (chart, private) in [(INTERVIEW, false), (private_reply.as_str(), true)] {
        let agent = BuiltinAgent::Codex;
        let f = fixture(
            agent,
            agent.fake().starting_mcp_servers().on_prompt(|turn| {
                if turn.prompt_text() == "Make a plan" {
                    questions(turn, json!([{"question":"When?"}]));
                    return FakeTurnEnd::end_turn().with_usage(usage());
                }
                FakeTurnEnd::failing(-32603, "Model overloaded")
            }),
        );
        let events = run_with(request(&f, chart), |handle, event| {
            if let RunnerEvent::QuestionsRequested { id, .. } = event {
                assert!(handle.answer_questions(id, vec!["Tomorrow".into()]));
            }
        });
        assert_eq!(
            run_status(&events),
            (RunExecutionState::Succeeded, None),
            "{events:?}"
        );
        let finished = step_finished(&events);
        assert_eq!(finished.status, RunStepStatus::Failed);
        assert_eq!(finished.tokens, TOKENS);
        if private {
            assert!(
                finished
                    .output
                    .contains("failed while preparing a private reply")
            );
            assert!(!format!("{events:?}").contains("Model overloaded"));
        } else {
            assert!(finished.output.contains("Model overloaded"));
        }
        assert_eq!(f.fake().received("session/prompt").len(), 2);
    }
}

#[test]
fn start_without_it_discards_abandoned_questions_and_preserves_effective_child_access() {
    let agent = BuiltinAgent::Codex;
    let attempts = AtomicU32::new(0);
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(move |turn| {
            match attempts.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    questions(turn, json!([{"question":"Abandoned?"}]));
                    report_docs_failed(agent, turn);
                    turn.wait_for_cancel(Duration::from_secs(10));
                    return FakeTurnEnd::cancelled();
                }
                1 => questions(turn, json!([{"question":"When?"}])),
                _ => turn.message("Done"),
            }
            FakeTurnEnd::end_turn()
        }),
    );
    for (id, source) in AGENT_FILES {
        if matches!(id, "lead" | "helper") {
            fs::write(
                f.repo
                    .join(BRUK_CONFIG_DIR)
                    .join("agents")
                    .join(format!("{id}.md")),
                source.replacen("---\n", "---\nmcp: [docs]\n", 1),
            )
            .unwrap();
        }
    }
    let source = INTERVIEW.replace("agent: worker", "agent: lead");
    let events = run_with(request(&f, &source), |control, event| match event {
        RunnerEvent::McpServersBlocked { gate_id, .. } => {
            assert!(control.resolve_gate(
                gate_id,
                GateDecision::StartWithout {
                    servers: vec!["docs".into()]
                }
            ));
        }
        RunnerEvent::QuestionsRequested { id, questions, .. } => {
            assert_eq!(questions.len(), 1, "{questions:?}");
            assert_eq!(questions[0].question, "When?");
            assert!(control.answer_questions(id, vec!["Tomorrow".into()]));
        }
        _ => {}
    });
    assert_eq!(
        run_status(&events),
        (RunExecutionState::Succeeded, None),
        "{events:?}"
    );
    assert_eq!(step_finished(&events).output, "Done");
    let prompts = f.fake().received("session/prompt");
    assert_eq!(prompts.len(), 3);
    assert_ne!(prompts[0]["sessionId"], prompts[1]["sessionId"]);
    assert_eq!(prompts[1]["sessionId"], prompts[2]["sessionId"]);
}

#[test]
fn a_provider_reporting_a_missing_bruk_server_cannot_publish_a_result() {
    let agent = BuiltinAgent::Claude;
    let f = fixture(
        agent,
        agent.fake().on_prompt(|turn| {
            turn.notice("warning", "MCP server \"bruk\" failed to start");
            turn.message("Not a deliverable");
            FakeTurnEnd::end_turn()
        }),
    );
    let events = run(request(&f, INTERVIEW));
    assert_eq!(
        step_finished(&events).status,
        RunStepStatus::Failed,
        "{events:?}"
    );
}

#[test]
fn losing_one_session_settles_its_waiting_sibling() {
    lose_one_session(false);
}

#[test]
fn losing_one_session_stops_an_answered_sibling_waiting_for_a_slot() {
    lose_one_session(true);
}

fn lose_one_session(answer_both: bool) {
    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(|turn| {
            questions(turn, json!([{"question":"When?"}]));
            FakeTurnEnd::end_turn()
        }),
    );
    let mut req = parallel_request(&f);
    let (control, rx) = spawn_workflow_run(req.clone());
    let mut rows = Vec::new();
    let mut events = Vec::new();
    while rows.len() < 2 {
        let event = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        if let RunnerEvent::QuestionsRequested { step_index, .. } = &event {
            rows.push(*step_index);
        }
        events.push(event);
    }
    control.interrupt();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let journal = standalone_journal(&req).unwrap();
    req.resume = Some(resume_info(journal.checkpoint().host()));
    let missing = fixture(agent, agent.fake().starting_mcp_servers());
    req.agent_modules = missing.request(req.default_sandbox).agent_modules;
    let resumed = if answer_both {
        // Start with both replies committed, so there is no race with dispatch.
        let store = Arc::new(Checkpoints::default());
        let mut saved = journal.clone();
        for (_, key, _) in journal.checkpoint().host().questions() {
            saved = saved
                .answer_questions(&key, &["Friday".into()], &*store)
                .unwrap();
        }
        collect_events(resume_with_store(req, saved, store), |_, _| {})
    } else {
        run_with(req, |control, event| {
            if let RunnerEvent::QuestionsRequested { id, step_index, .. } = event
                && *step_index == rows[0]
            {
                assert!(control.answer_questions(id, vec!["Friday".into()]));
            }
        })
    };
    assert_eq!(
        run_status(&resumed).0,
        RunExecutionState::Failed,
        "{resumed:?}"
    );
    let view =
        factory_runner::run_view_from_history("repo", "work", 1, events.iter().chain(&resumed));
    assert_eq!(view.steps[rows[0]].status, RunStepStatus::Failed);
    assert_eq!(view.steps[rows[1]].status, RunStepStatus::Stopped);
    assert!(view.steps[rows[1]].next_callout.is_none());
}

#[test]
fn feature_interview_restores_the_follow_up_without_approving_work() {
    use factory_storage::{JournalStore, ProjectDatabase};

    let agent = BuiltinAgent::Codex;
    let f = fixture(
        agent,
        agent.fake().starting_mcp_servers().on_prompt(|turn| {
            let prompt = turn.prompt_text();
            if prompt.contains("Interview the operator") {
                questions(turn, json!([{"question":"Who needs this?"}]));
            } else if prompt.contains("Groom a local ticket") {
                assert!(prompt.contains("nonblocking suggestions"));
                questions(turn, json!([{
                    "question":"Duplicate names block the rule. I recommend keeping them to preserve old titles.",
                    "options":["Keep duplicates", "Reject duplicates"]
                }]));
            } else if prompt.contains("Keep duplicates") {
                turn.message(&json!({
                    "title":"Rename records",
                    "criteria":[{"id":"AC-1","scope":"Rename","outcome":"Allow duplicate titles."}],
                    "decisions":[], "evidence":["README.md"], "open_questions":["Consider sorting later."],
                    "answers":[{"question":"Duplicates?", "options":["Keep duplicates","Reject duplicates"],
                                "recommendation":"Keep duplicates","answer":"Keep duplicates"}]
                }).to_string());
            } else if prompt.contains("Review grooming") {
                turn.message(r#"{"findings":[]}"#);
            } else if prompt.contains("Authors") {
                questions(turn, json!([{"question":"What may I decide?"}]));
            } else if prompt.contains("Wording") {
                turn.message(
                    &json!({
                        "user":"Authors", "problem":"No rename", "outcome":"Rename in place",
                        "success_signal":"Same ID", "scope":["Rename"], "non_goals":["Delete"],
                        "delegated":["Wording"], "reserved":["Scope"], "decisions":["Keep ID"],
                        "evidence":["README.md"]
                    })
                    .to_string(),
                );
            } else {
                return FakeTurnEnd::failing(-32603, "Unexpected prompt");
            }
            FakeTurnEnd::end_turn().with_usage(usage())
        }),
    );
    // Stop after explicit ticket approval, before planning needs project checks.
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    let mut chart = req
        .catalog
        .resolve_workflow("builtin/local-feature")
        .unwrap()
        .document()
        .unwrap()
        .authored()
        .clone();
    chart["states"]["ticket_approval"]["invoke"]["onDone"][1]["target"] = json!("finished");
    chart["states"]["finished"] = json!({"type":"final"});
    req.workflow = WorkflowDef::parse_yaml(
        "local-feature",
        &chart.to_string(),
        DefinitionOrigin::BuiltIn,
        "local-feature.yaml",
    )
    .unwrap();
    req.inputs.insert("feature".into(), "Rename".into());
    req.use_isolated_worktrees = true;
    let dev =
        factory_config::profile::Launch::isolated_dev(f._home.path(), Some("interview")).unwrap();
    let profile = dev.profile().unwrap();
    let db = ProjectDatabase::open_profile(profile).unwrap();
    req.project_id = db.register_project("repo", &f.repo, "main", "").unwrap().id;
    req.runtime_root = profile.home().run_dir(&req.run_id);
    let launch = |req: &WorkflowRunRequest, db, journal| Launch {
        frozen: req.catalog.charts.freeze_document(&req.workflow).unwrap(),
        registry: req.catalog.charts.registry.clone(),
        journal,
        store: Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), req.project_id)),
        task: String::new(),
        input_keys: vec![],
    };
    let (handle, rx) = spawn(req.clone(), launch(&req, db, None));
    let mut prepared = false;
    let key = loop {
        match rx.recv_timeout(Duration::from_secs(15)).unwrap() {
            RunnerEvent::ApprovalRequested { gate_id, .. } => {
                assert!(!prepared);
                prepared = true;
                assert!(handle.resolve_gate(&gate_id, GateDecision::Approve { note: None }));
            }
            RunnerEvent::QuestionsRequested { id, questions, .. } => {
                assert!(prepared);
                if questions[0].question == "Who needs this?" {
                    assert!(handle.answer_questions(&id, vec!["Authors".into()]));
                } else {
                    assert_eq!(questions[0].question, "What may I decide?");
                    break id;
                }
            }
            e @ RunnerEvent::RunFinished { .. } => panic!("{e:?}"),
            _ => {}
        }
    };
    handle.interrupt();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let journal = db
        .workflow_journal(req.project_id, &req.run_id)
        .unwrap()
        .unwrap();
    assert!(journal.waiting_for_answers());
    req.resume = Some(resume_info(journal.checkpoint().host()));
    let restart = launch(&req, db, Some(journal));
    let (handle, rx) = spawn(req.clone(), restart);
    let blocker = loop {
        match rx.recv_timeout(Duration::from_secs(15)).unwrap() {
            RunnerEvent::QuestionsRequested { id, .. } if id == key => {
                assert!(!handle.resolve_gate(&id, GateDecision::Approve { note: None }));
                assert!(handle.answer_questions(&id, vec!["Wording".into()]));
                assert!(!handle.answer_questions(&id, vec!["Wording".into()]));
            }
            RunnerEvent::QuestionsRequested { id, questions, .. } => {
                assert!(questions[0].question.contains("recommend"));
                assert_eq!(
                    questions[0].options,
                    ["Keep duplicates", "Reject duplicates"]
                );
                break id;
            }
            RunnerEvent::ApprovalRequested { .. } => panic!("unexpected approval"),
            event @ RunnerEvent::RunFinished { .. } => panic!("{event:?}"),
            _ => {}
        }
    };
    handle.interrupt();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(10)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let db = ProjectDatabase::open_profile(profile).unwrap();
    let journal = db
        .workflow_journal(req.project_id, &req.run_id)
        .unwrap()
        .unwrap();
    assert!(journal.waiting_for_answers());
    req.resume = Some(resume_info(journal.checkpoint().host()));
    let restart = launch(&req, db, Some(journal));
    let mut ticket = false;
    let events = collect_events(spawn(req, restart), |handle, event| match event {
        RunnerEvent::QuestionsRequested { id, .. } => {
            assert_eq!(*id, blocker);
            assert!(!handle.resolve_gate(id, GateDecision::Approve { note: None }));
            assert!(handle.answer_questions(id, vec!["Keep duplicates".into()]));
            assert!(!handle.answer_questions(id, vec!["Keep duplicates".into()]));
        }
        RunnerEvent::ApprovalRequested {
            gate_id, prompt, ..
        } => {
            assert!(prompt.contains("local ticket"));
            assert!(!ticket);
            ticket = true;
            assert!(handle.resolve_gate(gate_id, GateDecision::Approve { note: None }));
        }
        _ => {}
    });
    assert_eq!(
        run_status(&events),
        (RunExecutionState::Succeeded, None),
        "{events:?}"
    );
    assert!(ticket);
    let turns = f.fake().received("session/prompt");
    assert_eq!(turns.len(), 6);
    assert_eq!(turns[3]["sessionId"], turns[4]["sessionId"]);
    assert_ne!(turns[3]["sessionId"], turns[5]["sessionId"]);
    assert!(
        turns[..3]
            .iter()
            .all(|turn| turn["sessionId"] == turns[0]["sessionId"])
    );
}
