use super::*;
use crate::telemetry::{Confidence, Operation, Outcome};

#[test]
fn session_trace_spans_startup_and_refusal_recovery_on_a_worker() {
    let workspace = Arc::new(Mutex::new(PathBuf::new()));
    let f = fixture(Agent::Codex, codex_turn(Arc::clone(&workspace)));
    *lock(&workspace) = f.workspace.clone();
    let sink = f.host.telemetry.record("test");
    let step = f.host.telemetry.start(Operation::Step);
    let parent = step.context().context;
    let (session, _) = f.open(
        f.request(SandboxMode::WorkspaceWrite)
            .with_agent_id("confidential")
            .with_telemetry(step.context()),
    );
    let result =
        thread::spawn(move || session.prompt(PromptRequest::text("fetch"), &CancelToken::new()))
            .join()
            .unwrap()
            .unwrap();
    assert_eq!(result.recovery_prompts, 1);
    let records = sink.spans();
    let spans: Vec<_> = records
        .iter()
        .filter(|s| {
            matches!(
                s.operation,
                Operation::Turn | Operation::Prompt | Operation::Session
            )
        })
        .collect();
    let [start, first, second, turn] = spans[..] else {
        panic!("{spans:?}")
    };
    assert_eq!(turn.operation, Operation::Turn);
    assert_eq!(start.operation, Operation::Session);
    assert_eq!(turn.parent_id.as_ref(), Some(&parent.span_id));
    assert_eq!(turn.outcome, Outcome::Success);
    for span in [start, first, second] {
        assert_eq!(span.context.trace_id, parent.trace_id);
        assert_eq!(span.parent_id.as_ref(), Some(&turn.context.span_id));
        assert_eq!(span.fields.turn_id.as_ref(), Some(&turn.context.span_id));
        assert_eq!(span.fields.agent_id, turn.fields.agent_id);
        assert_eq!(span.fields.content.prompt, None);
        assert_eq!(span.fields.content.reply, None);
    }
    assert_ne!(turn.fields.agent_id.as_deref(), Some("confidential"));
    let denied = records
        .iter()
        .find(|s| s.operation == Operation::Permission)
        .unwrap();
    assert_eq!(denied.outcome, Outcome::Denied);
    assert_eq!(denied.fields.turn_id, turn.fields.turn_id);
    assert_eq!(first.fields.acp_stop, Some(StopReason::Cancelled));
    assert_eq!(first.fields.attempt, Some(1));
    assert_eq!(first.outcome, Outcome::Refused);
    assert_eq!(second.fields.attempt, Some(2));
    assert_eq!(second.fields.acp_stop, Some(StopReason::EndTurn));
}

#[test]
fn session_trace_finishes_startup_failure_before_any_prompt() {
    let f = fixture_with(Agent::Claude, |agent| {
        agent.failing_opens(-1, "secret", None)
    });
    let sink = f.host.telemetry.record("test");
    assert!(
        f.host
            .open_session(
                f.request(SandboxMode::WorkspaceWrite),
                Arc::new(|_| {}),
                &CancelToken::new()
            )
            .is_err()
    );
    let spans = sink.spans();
    let [start, turn] = &spans[..] else {
        panic!("{spans:?}")
    };
    assert_eq!(start.operation, Operation::Session);
    assert_eq!(start.parent_id.as_ref(), Some(&turn.context.span_id));
    assert_eq!(start.outcome, Outcome::Failure);
    assert_eq!(turn.outcome, Outcome::Failure);
    assert!(!serde_json::to_string(&spans).unwrap().contains("secret"));
}

#[test]
fn session_trace_keeps_ambiguous_provider_result_distinct_from_end_turn() {
    let f = fixture(Agent::Antigravity, |turn| {
        turn.message("⚠ agent executor error: generating and executing: Error 400");
        FakeTurnEnd::end_turn()
    });
    let sink = f.host.telemetry.record("test");
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    for _ in 0..2 {
        let result = session
            .prompt(PromptRequest::text("test"), &CancelToken::new())
            .unwrap();
        assert!(result.message_text.contains("Error 400"));
    }
    let turns: Vec<_> = sink
        .spans()
        .into_iter()
        .filter(|s| s.operation == Operation::Turn)
        .collect();
    assert_eq!(turns.len(), 2);
    assert_ne!(turns[0].context.trace_id, turns[1].context.trace_id);
    for turn in turns {
        assert_eq!(turn.fields.acp_stop, Some(StopReason::EndTurn));
        assert_eq!(turn.outcome, Outcome::Success);
        assert_eq!(turn.fields.provider_outcome, Some(Outcome::Unknown));
        assert_eq!(turn.fields.confidence, Some(Confidence::Uncertain));
    }
}

#[test]
fn session_trace_keeps_concurrent_prompts_under_their_own_roots() {
    let f = fixture(Agent::Claude, |turn| {
        turn.message("ok");
        FakeTurnEnd::end_turn()
    });
    let sink = f.host.telemetry.record("test");
    let roots = [
        f.host.telemetry.start(Operation::Chat),
        f.host.telemetry.start(Operation::Run),
    ];
    thread::scope(|scope| {
        for root in &roots {
            let (session, _) = f.open(
                f.request(SandboxMode::WorkspaceWrite)
                    .with_telemetry(root.context()),
            );
            scope.spawn(move || {
                session
                    .prompt(PromptRequest::text("go"), &CancelToken::new())
                    .unwrap()
            });
        }
    });
    for root in roots {
        let context = root.context().context;
        let tree: Vec<_> = sink
            .spans()
            .into_iter()
            .filter(|s| s.context.trace_id == context.trace_id)
            .collect();
        let [start, prompt, turn] = &tree[..] else {
            panic!("{tree:?}")
        };
        assert_eq!(turn.parent_id.as_ref(), Some(&context.span_id));
        assert_eq!(prompt.parent_id.as_ref(), Some(&turn.context.span_id));
        assert_eq!(start.parent_id, prompt.parent_id);
    }
}

#[test]
fn session_trace_matches_repeated_tool_updates_and_structured_exit_per_prompt() {
    let f = fixture(Agent::Antigravity, |turn| {
        let code: i64 = turn.prompt_text().parse().unwrap();
        turn.tool_call(json!({"toolCallId":"same","kind":"execute","title":"private","status":"in_progress","rawInput":{"command":"private"}}));
        for status in ["pending", "in_progress", "completed", "completed"] {
            turn.tool_call_update(json!({"toolCallId":"same","status":status,"rawOutput":{"exit_code":code,"stdout":"private"}}));
        }
        turn.message("worked around it");
        FakeTurnEnd::end_turn()
    });
    let sink = f.host.telemetry.record("test");
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    for code in ["7", "0"] {
        let result = session
            .prompt(PromptRequest::text(code), &CancelToken::new())
            .unwrap();
        assert_eq!(result.message_text, "worked around it");
        assert_eq!(result.failure(), None);
    }
    let spans = sink.spans();
    let tools: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Tool)
        .collect();
    let [failed, ok] = tools[..] else {
        panic!("{tools:?}")
    };
    assert_eq!(failed.outcome, Outcome::Failure);
    assert_eq!(failed.fields.exit_code, Some(7));
    assert_eq!(ok.outcome, Outcome::Success);
    assert_eq!(ok.fields.exit_code, Some(0));
    assert_ne!(failed.fields.tool_id, ok.fields.tool_id);
    for tool in tools {
        assert!(spans.iter().any(|s| s.operation == Operation::Prompt
            && Some(&s.context.span_id) == tool.parent_id.as_ref()));
    }
    assert!(!serde_json::to_string(&spans).unwrap().contains("private"));
}

#[test]
fn turn_usage_matches_acp_and_metrics_without_adding_model_rows_or_snapshots() {
    use crate::telemetry::Record;
    for agent in [Agent::Codex, Agent::Claude, Agent::Antigravity] {
        let f = fixture(agent, move |turn| {
            let tokens = |n| {
                json!({"totalTokens":120*n, "inputTokens":70*n, "cachedReadTokens":30*n,
                              "outputTokens":20*n, "thoughtTokens":7*n})
            };
            if agent == Agent::Claude {
                turn.update(
                    json!({"sessionUpdate":"usage_update","used":5000,"size":200000,
                    "cost":{"currency":"USD","amount":0.002088},
                    "_meta":{"_claude/model":"claude-haiku-5-5"}}),
                );
                return FakeTurnEnd::end_turn()
                    .with_usage(
                        json!({"totalTokens":240,"inputTokens":120,"cachedReadTokens":60,
                        "cachedWriteTokens":20,"outputTokens":40}),
                    )
                    .with_meta(json!({"modelUsage":[{"totalTokens":360}]}));
            }
            for n in [1, 2, 2] {
                turn.update(
                    json!({"sessionUpdate":"usage_update","used":4096,"size":200000,
                    "_meta":{"antigravity":{"turnUsage":tokens(n)}}}),
                );
            }
            FakeTurnEnd::end_turn().with_usage(tokens(2))
        });
        let sink = f.host.telemetry.record("test");
        let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
        let result = session
            .prompt(PromptRequest::text("go"), &CancelToken::new())
            .unwrap();
        let main = result.usage.unwrap();
        assert_eq!(main.total_tokens(), 240);
        let spans = sink.spans();
        let span = spans
            .iter()
            .find(|s| s.operation == Operation::Turn)
            .unwrap();
        assert_eq!(span.fields.tokens_reported, Some(true));
        assert!(!span.fields.incomplete);
        let report = span.fields.usage.as_ref().unwrap();
        assert_eq!(spans.iter().filter(|s| s.fields.usage.is_some()).count(), 1);
        assert_eq!(report.total_tokens(), main.total_tokens());
        if agent == Agent::Claude {
            assert_eq!(report.cost_micros, Some(2088));
            assert_eq!(report.cache_write_tokens, 20);
            assert_eq!(
                span.fields.reported_model.as_deref(),
                Some("claude-haiku-5-5")
            );
        } else {
            assert_eq!(report.cost_micros, None);
            assert_eq!(
                (
                    report.input_tokens,
                    report.cache_read_tokens,
                    report.output_tokens,
                    report.reasoning_tokens
                ),
                (140, 60, 26, 14)
            );
            assert_eq!(span.fields.reported_model, None);
        }
        let metrics: f64 = sink
            .records()
            .into_iter()
            .filter_map(|r| match r {
                Record::Metric(m) if m.name == "bruk.usage.tokens" => Some(m.value),
                _ => None,
            })
            .sum();
        assert_eq!(metrics, 240.);
    }
}

#[test]
fn an_aborted_prompt_keeps_the_last_snapshot_and_never_reuses_it() {
    let f = fixture(Agent::Antigravity, |turn| {
        let mut update = json!({"sessionUpdate":"usage_update","used":120,"size":1048576});
        if turn.prompt_text() == "partial" {
            update["_meta"] = json!({"antigravity":{"turnUsage":{"inputTokens":70,"outputTokens":20,"cachedReadTokens":30,"thoughtTokens":7,"totalTokens":120}}});
            turn.update(update);
            return FakeTurnEnd::failing(-32603, "stream ended");
        }
        turn.update(update);
        if turn.prompt_text() == "zero" {
            FakeTurnEnd::end_turn()
                .with_usage(json!({"totalTokens":0,"inputTokens":0,"outputTokens":0}))
        } else {
            FakeTurnEnd::end_turn()
        }
    });
    let sink = f.host.telemetry.record("test");
    let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
    let run = |text| session.prompt(PromptRequest::text(text), &CancelToken::new());
    assert_eq!(
        run("partial").unwrap_err().usage.unwrap().total_tokens(),
        120
    );
    run("absent").unwrap();
    run("zero").unwrap();
    let turns: Vec<_> = sink
        .spans()
        .into_iter()
        .filter(|s| s.operation == Operation::Turn)
        .collect();
    assert!(turns[0].fields.incomplete);
    assert_eq!(turns[0].fields.source, Some(crate::telemetry::Source::Acp));
    assert_eq!(turns[0].fields.usage.as_ref().unwrap().total_tokens(), 120);
    assert!(turns[1].fields.usage.is_none());
    assert_eq!(turns[1].fields.tokens_reported, Some(false));
    assert_eq!(turns[2].fields.tokens_reported, Some(true));
    assert_eq!(turns[2].fields.usage.as_ref().unwrap().total_tokens(), 0);
}

/// BRUK-552's synthetic ACP capture. Group interleaved streams by the
/// case-local session alias. Each open and resume starts a fresh prompt.
#[test]
fn managed_antigravity_acp_replay() {
    use std::collections::{BTreeMap, BTreeSet};

    let records = include_str!("antigravity-1.5.30.jsonl");
    assert_eq!(records.lines().count(), 137);
    let mut pending = BTreeMap::new();
    let mut prompts = Vec::new();
    for line in records.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        let key = (
            row["case"].as_str().unwrap().to_owned(),
            row["sessionId"].as_str().unwrap().to_owned(),
        );
        match row["method"].as_str().unwrap() {
            "session/new" | "session/resume" => assert!(pending.insert(key, Vec::new()).is_none()),
            "session/update" => {
                let mut update = row["update"].clone();
                // The sanitized fixture retains only the name in place
                // of the protocol's required human-readable title.
                if let Some(name) = update.get("name").cloned() {
                    update["title"] = json!(format!("Run {}", name.as_str().unwrap()));
                }
                pending.get_mut(&key).unwrap().push(update);
            }
            "session/prompt" => {
                let updates = pending.remove(&key).unwrap();
                prompts.push((key.0, updates, row["result"].clone()));
            }
            other => panic!("unexpected {other}"),
        }
    }
    assert!(pending.is_empty());
    assert_eq!(prompts.len(), 22);
    let scripts = prompts.clone();
    let f = fixture_with(Agent::Antigravity, move |fake| {
        let options = json!([
            {"id":"mode","name":"Mode","type":"select","category":"mode",
             "currentValue":"default","options":[{"name":"default","value":"default"}]},
            {"id":"model","name":"Model","type":"select","category":"model",
             "currentValue":"gemini-3.8-flash","options":[{"name":"Flash","value":"gemini-3.8-flash"}]}
        ]);
        fake.with_config_options(options).on_prompt(move |turn| {
            let (_, updates, result) = &scripts[turn.prompt_text().parse::<usize>().unwrap()];
            for update in updates {
                turn.update(update.clone());
            }
            let mut end = FakeTurnEnd::new(result["stopReason"].as_str().unwrap());
            end.usage = result.get("usage").cloned();
            end
        })
    });
    let sink = f.host.telemetry.record("test");
    let mut trace_ids = BTreeSet::new();
    let mut command_ids = BTreeSet::new();
    let mut delegated = 0;
    for (index, (case, _, result)) in prompts.iter().enumerate() {
        let (session, _) = f.open(f.request(SandboxMode::WorkspaceWrite));
        let reply = session
            .prompt(PromptRequest::text(index.to_string()), &CancelToken::new())
            .unwrap();
        let spans = sink.spans();
        let turn = spans.last().unwrap();
        assert_eq!(turn.operation, Operation::Turn);
        let trace = &turn.context.trace_id;
        assert!(trace_ids.insert(trace.clone()));
        let fields = &turn.fields;
        let tokens = fields.usage.as_ref().map(|report| {
            assert_eq!(report.cost_micros, None);
            report.total_tokens()
        });
        assert_eq!(tokens, result["usage"]["totalTokens"].as_u64(), "{case}");
        assert_eq!(fields.reported_model, None);
        assert_eq!(fields.configured_model.as_deref(), Some("gemini-3.8-flash"));
        assert_eq!(fields.acp_stop, Some(reply.stop_reason));
        match case.as_str() {
            "fail" | "broken" | "quota" | "quote" => {
                assert_eq!(turn.outcome, Outcome::Success);
                assert_eq!(fields.provider_outcome, Some(Outcome::Unknown));
                assert!(reply.message_text.contains("⚠ agent executor error:"));
                assert!(fields.incomplete);
            }
            "cancel" => assert_eq!(turn.outcome, Outcome::Cancelled),
            "lead" => {
                assert!(
                    !spans
                        .iter()
                        .any(|s| s.context.trace_id == *trace && s.operation == Operation::Tool)
                );
                delegated += tokens.unwrap();
            }
            case if case.starts_with("tool") => {
                let tools: Vec<_> = spans
                    .iter()
                    .filter(|s| s.context.trace_id == *trace && s.operation == Operation::Tool)
                    .collect();
                assert_eq!(tools.len(), 1);
                let tool = tools[0];
                let bad = case == "toolbad";
                assert_eq!(tool.fields.exit_code, Some(if bad { 7 } else { 0 }));
                assert_eq!(tool.fields.stop, Some(Outcome::Success));
                assert_eq!(
                    tool.outcome,
                    if bad {
                        Outcome::Failure
                    } else {
                        Outcome::Success
                    }
                );
                assert!(command_ids.insert(tool.fields.tool_id.clone().unwrap()));
                assert_eq!(turn.outcome, Outcome::Success);
                assert_eq!(tokens, Some(240));
            }
            _ => assert_eq!(turn.outcome, Outcome::Success),
        }
    }
    assert_eq!(delegated, 480);
    let spans = sink.spans();
    assert!(!spans.iter().any(|s| matches!(
        s.operation,
        Operation::ModelRequest | Operation::HttpAttempt | Operation::Usage
    )));
    let json = serde_json::to_string(&spans).unwrap();
    for private in ["ANSWER552", "ERROR552", "cmd552", "step-1"] {
        assert!(!json.contains(private));
    }
}
