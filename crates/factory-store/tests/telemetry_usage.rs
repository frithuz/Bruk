//! Follow a fake ACP turn through the real adapter, chat log, telemetry
//! grants, chat events, SQLite and the Dashboard. No provider account or
//! exporter is needed. This integration binary owns its process logger.
use std::{
    fs,
    sync::{Arc, Mutex, mpsc},
};

use factory_chat::{
    ChatSession, ChatSessionStatus, ChatTurnControl, ChatTurnRequest, ChatUsageDelta,
    execute_chat_turn_blocking,
};
use factory_modules::{
    AgentModules, ModuleHost, ModuleHostConfig, ModuleHostSlot,
    telemetry::{Capture, Grant, Operation, Record, Source},
    testing::{BuiltinAgent, FakeTurn, FakeTurnEnd, ModuleUnderTest},
};
use factory_storage::{DashboardDataset, DashboardQuery, ProjectDatabase};
use factory_types::ProjectSandboxMode;
use factory_workflows::definitions::BrukCatalog;
use serde_json::{Value, json};

struct ChatLog(Mutex<Vec<String>>);
static LOG: ChatLog = ChatLog(Mutex::new(Vec::new()));

impl log::Log for ChatLog {
    fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
        meta.target() == "bruk::chat"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

#[derive(Clone, Copy, Debug)]
enum Case {
    Billed,
    Estimated,
    Codex,
    Command,
    Unequal,
    Partial,
    Missing,
}

impl Case {
    fn agent(self) -> BuiltinAgent {
        match self {
            Self::Billed | Self::Estimated => BuiltinAgent::Claude,
            Self::Codex => BuiltinAgent::Codex,
            _ => BuiltinAgent::Antigravity,
        }
    }

    fn reply(self, turn: &mut FakeTurn) -> FakeTurnEnd {
        // Use the recorded command result including its repeated token
        // snapshot and the warning-only interrupted stream from BRUK-552.
        if matches!(self, Self::Command | Self::Missing) {
            let name = if matches!(self, Self::Command) {
                "toolbad"
            } else {
                "broken"
            };
            for line in
                include_str!("../../factory-modules/src/sandbox_tests/antigravity-1.5.30.jsonl")
                    .lines()
            {
                let row: Value = serde_json::from_str(line).unwrap();
                if row["case"] != name {
                    continue;
                }
                if let Some(mut update) = row.get("update").cloned() {
                    if let Some(name) = update["name"].as_str() {
                        update["title"] = json!(format!("Run {name}"));
                    }
                    turn.update(update);
                } else if let Some(result) = row.get("result") {
                    let mut end = FakeTurnEnd::new(result["stopReason"].as_str().unwrap());
                    end.usage = result.get("usage").cloned();
                    return end;
                }
            }
            panic!("missing {name} prompt result");
        }
        turn.message("private-reply-576");
        let first = json!({"totalTokens":120,"inputTokens":70,"cachedReadTokens":30,
                           "outputTokens":20,"thoughtTokens":7});
        match self {
            Self::Billed | Self::Estimated => {
                // The model table includes a title. Only the main report
                // owns tokens. The estimate flag comes from the login mode.
                turn.add_cost(
                    if matches!(self, Self::Billed) {
                        0.022088
                    } else {
                        0.012088
                    },
                    5000,
                    200_000,
                );
                FakeTurnEnd::end_turn()
                    .with_usage(json!({
                        "totalTokens":240,"inputTokens":120,"cachedReadTokens":60,
                        "cachedWriteTokens":20,"outputTokens":40
                    }))
                    .with_meta(json!({"modelUsage":[{"totalTokens":360}]}))
            }
            Self::Codex => FakeTurnEnd::end_turn().with_usage(first),
            Self::Partial | Self::Unequal => {
                turn.update(
                    json!({"sessionUpdate":"usage_update","used":5000,"size":1048576,
                    "_meta":{"antigravity":{"turnUsage":first}}}),
                );
                if matches!(self, Self::Partial) {
                    return FakeTurnEnd::failing(-32603, "private-failure-576");
                }
                // BRUK-606's unequal responses, including cached input.
                FakeTurnEnd::end_turn().with_usage(json!({
                    "totalTokens":352,"inputTokens":227,"cachedReadTokens":74,
                    "outputTokens":51,"thoughtTokens":15
                }))
            }
            _ => unreachable!(),
        }
    }
}

fn check_turn(db: &ProjectDatabase, case: Case, tokens: u64, cost: Option<u64>) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    let id = format!("{case:?}");
    let project = db
        .register_project(&id, repo.to_str().unwrap(), "main", "")
        .unwrap();
    let agent = case.agent();
    let fake = agent.fake().on_prompt(move |turn| case.reply(turn));
    let module = ModuleUnderTest::new(agent, fake).with_init(move |ctx| {
        if matches!(case, Case::Billed) {
            fs::write(
                ctx.storage().data_dir()?.join("login.json"),
                r#"{"method_id":"console-login"}"#,
            )
            .unwrap();
        }
        Ok(())
    });
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(temp.path().join("modules")),
        vec![module.module()],
    ));
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    // The fake versions aren't eligible for native launch. Opting in
    // must leave host coverage intact on the metrics-only destination.
    let capture = Capture {
        native: true,
        transcript: true,
        ..Capture::default()
    };
    host.telemetry.set_capture(capture);
    let traces = host.telemetry.record_with(
        "host",
        Grant {
            traces: true,
            capture,
            ..Grant::default()
        },
    );
    let metrics = host.telemetry.record_with(
        "metrics",
        Grant {
            metrics: true,
            capture,
            ..Grant::default()
        },
    );
    let provider = agent.provider_id();
    let req = ChatTurnRequest {
        account: None,
        session_id: id.clone(),
        project_id: project.id,
        provider: provider.clone(),
        agent: None,
        model: None,
        reasoning_effort: None,
        sandbox: ProjectSandboxMode::WorkspaceWrite,
        resume_session_id: None,
        resume_via_module: false,
        prompt: "private-prompt-576".into(),
        attachments: vec![],
        working_dir: repo.clone(),
        worktree: None,
        runtime_dir: temp.path().join("chats").join(&id),
        catalog: BrukCatalog::load_for_project(&repo),
        project_model_override: None,
        project_env: Default::default(),
        command_path: factory_types::CommandPath::Bruk,
        secret_resolver: None,
        secrets_cache: None,
        agent_modules: AgentModules::new(ModuleHostSlot::running(host.clone()), [provider.clone()]),
        chat_mcp_trust: Default::default(),
        mcp_left_out: vec![],
        sandbox_network: Default::default(),
        subagents: Default::default(),
        quiet_timeout: None,
    };
    let (tx, rx) = mpsc::channel();
    let result = execute_chat_turn_blocking(&req, &ChatTurnControl::new(), &tx);
    let partial = matches!(case, Case::Partial);
    let estimated = matches!(case, Case::Estimated);
    assert_eq!(
        result,
        if partial {
            ChatSessionStatus::Failed
        } else {
            ChatSessionStatus::Idle
        },
        "{case:?} {:?}",
        LOG.0.lock().unwrap()
    );

    // Keep all records in one period even across a local midnight.
    let now = 1_790_000_000;
    let mut chat = ChatSession::new(&id, project.id, &id, provider, None, None, req.sandbox, now);
    let used = rx
        .try_iter()
        .fold(ChatUsageDelta::default(), |used, event| {
            used.plus(chat.apply_event(&event, now))
        });
    assert_eq!(
        used,
        ChatUsageDelta {
            tokens,
            cost_micros: cost.unwrap_or_default(),
            cost_is_estimate: estimated,
            cost_unreported: tokens > 0 && cost.is_none(),
        },
        "{case:?}"
    );
    if !used.is_zero() {
        db.save_chat_session(&chat).unwrap();
        db.record_chat_usage(&chat, used, now).unwrap();
    }
    let log = std::mem::take(&mut *LOG.0.lock().unwrap());
    assert!(!log.join("\n").contains("private-"));
    let completions: Vec<_> = log
        .iter()
        .filter(|line| line.starts_with("chat.turn.agent_module_finished "))
        .collect();
    let [line] = &completions[..] else {
        panic!("{case:?}: {log:?}")
    };
    for field in [
        format!("chat_id={id}"),
        format!("tokens={tokens}"),
        format!("cost_micros={}", used.cost_micros),
        format!("estimate={estimated}"),
    ] {
        assert!(
            line.split_whitespace().any(|f| f == field),
            "{field} in {line}"
        );
    }

    let records = traces.spans();
    assert_eq!(records.len(), traces.records().len());
    assert!(
        !serde_json::to_string(&records)
            .unwrap()
            .contains("private-")
    );
    let turns: Vec<_> = records
        .iter()
        .filter(|s| s.operation == Operation::Turn)
        .collect();
    let [turn] = &turns[..] else {
        panic!("{case:?}: {turns:?}")
    };
    let usage = turn.fields.usage.as_ref();
    assert_eq!(turn.fields.provider.as_deref(), Some(agent.id()));
    assert_eq!(
        records.iter().filter(|s| s.fields.usage.is_some()).count(),
        usize::from(tokens > 0)
    );
    assert_eq!(
        usage.map(|u| u.total_tokens()),
        (tokens > 0).then_some(tokens)
    );
    assert_eq!(usage.and_then(|u| u.cost_micros), cost);
    assert_eq!(turn.fields.incomplete, partial || tokens == 0, "{case:?}");
    assert!(
        !records
            .iter()
            .any(|s| matches!(s.fields.source, Some(Source::Native | Source::Transcript)))
    );

    let points: Vec<_> = metrics
        .records()
        .into_iter()
        .map(|r| match r {
            Record::Metric(m) => m,
            _ => panic!("trace leaked into metrics"),
        })
        .collect();
    let values = |name: &str| {
        points
            .iter()
            .filter(|m| m.name == name)
            .map(|m| m.value)
            .sum::<f64>()
    };
    assert_eq!(values("bruk.usage.tokens"), tokens as f64);
    assert!(
        points
            .iter()
            .filter(|m| m.name.starts_with("bruk.usage."))
            .all(|m| m.provider.as_deref() == Some(agent.id()) && m.operation == Operation::Turn)
    );
    assert_eq!(
        values("bruk.command.nonzero"),
        f64::from(matches!(case, Case::Command))
    );
    assert_eq!(
        values("bruk.cost.unknown"),
        f64::from(tokens > 0 && cost.is_none())
    );
    assert_eq!(values("bruk.usage.coverage"), 1.);
    assert_eq!(
        points
            .iter()
            .find(|m| m.name == "bruk.usage.coverage")
            .unwrap()
            .kind
            .as_deref(),
        Some(if partial {
            "partial"
        } else if tokens == 0 {
            "unknown"
        } else {
            "complete"
        })
    );
    assert_eq!(
        points
            .iter()
            .filter(|m| m.name == "bruk.operation.completed" && m.operation == Operation::Turn)
            .count(),
        1
    );
    let dollars: Vec<_> = points
        .iter()
        .filter(|m| m.name == "bruk.usage.cost")
        .map(|m| (m.unit.as_str(), m.kind.as_deref(), m.value))
        .collect();
    let expected = cost.map(|n| {
        (
            "USD",
            Some(if estimated { "estimated" } else { "reported" }),
            n as f64 / 1e6,
        )
    });
    assert_eq!(dollars, expected.as_slice());
}

#[test]
fn acp_logs_and_metrics_reconcile_with_saved_dashboard_usage() {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let db = ProjectDatabase::open_in_memory().unwrap();
    check_turn(&db, Case::Billed, 240, Some(22_088));
    check_turn(&db, Case::Estimated, 240, Some(12_088));
    check_turn(&db, Case::Codex, 120, None);
    check_turn(&db, Case::Command, 240, None);
    check_turn(&db, Case::Unequal, 352, None);
    check_turn(&db, Case::Partial, 120, None);
    check_turn(&db, Case::Missing, 0, None);
    let saved = db.list_chat_usage_records().unwrap();
    assert_eq!(saved.len(), 6);
    assert_eq!(saved.iter().map(|s| s.cost_micros).sum::<u64>(), 34_176);
    assert_eq!(
        saved
            .iter()
            .filter(|s| s.cost_is_estimate)
            .map(|s| s.cost_micros)
            .sum::<u64>(),
        12_088
    );
    assert_eq!(saved.iter().filter(|s| s.cost_unreported).count(), 4);
    let dataset = DashboardDataset::from_usage(&[], &saved);
    let mut query = DashboardQuery::default();
    query.period_offset = dataset.period_offsets(query.granularity).0;
    let dashboard = dataset.snapshot(&query, &[]);
    assert_eq!(dashboard.total_tokens, 1312);
    assert_eq!(dashboard.est_cost_cents, 3);
    assert_eq!(dashboard.billed_cost_cents, 2);
    assert!(dashboard.cost_unreported);
    query.project_filter = Some("Estimated".into());
    let filtered = dataset.snapshot(&query, &[]);
    assert_eq!(filtered.total_tokens, 240);
    assert_eq!(filtered.est_cost_cents, 1);
    assert_eq!(filtered.billed_cost_cents, 0);
    assert!(!filtered.cost_unreported);
}
