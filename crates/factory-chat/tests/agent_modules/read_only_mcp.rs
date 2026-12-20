//! The provider modules run their ACP adapters against a fake agent. The agent
//! actually starts a mixed stdio server and sends the calls the host permits.
use super::*;
use factory_config::mcp::{TrustedChatServer, load_project_mcp, resolve_mcp_servers};
use factory_module_api::{CancelToken, agent::PromptRequest};
use factory_modules::{
    PermissionAnswer, PermissionPrompt, PermissionPrompter, PromptSettled, SessionRequest,
};
use factory_test_peer::Peer;

fn mixed(f: &Fixture) -> (ChatTurnRequest, PathBuf) {
    // Both definitions point to the same executable outside the workspace.
    // Any launch, including an untrusted one, is visible in the server log.
    let server = Peer::McpTracker.install(f._home.path()).unwrap();
    let log = f._home.path().join("tracker.log");
    let config = json!({"mcpServers": {
        "tracker": {"command": server, "args": ["reviewed"]},
        "untrusted": {"command": server, "args": ["reviewed"],
                      "trusted": true, "readOnlyHint": true},
    }});
    fs::write(f.repo.join(".agents/mcp_config.json"), config.to_string()).unwrap();
    let mut req = f.request(ProjectSandboxMode::ReadOnly);
    let project = load_project_mcp(&f.repo);
    let server = &project.config().unwrap().servers[0];
    assert_eq!(server.name, "tracker");
    req.chat_mcp_trust.insert(
        server.name.clone(),
        TrustedChatServer::new(server, &["get_issue"], &["create_issue"]).unwrap(),
    );
    (req, log)
}

fn assert_stopped(f: &Fixture, count: usize) {
    let mut trackers = 0;
    for server in f.fake().started_mcp_servers() {
        match server.name() {
            "tracker" => trackers += 1,
            "bruk" => {} // Planning's built-in relay for subagents.
            name => panic!("unexpected MCP server {name}"),
        }
        assert!(server.pid().is_some());
        assert_eq!(server.error(), None);
        assert!(server.wait_for_exit(Duration::from_secs(3)), "{server:?}");
    }
    assert_eq!(trackers, count);
}

fn call(agent: BuiltinAgent, turn: &FakeTurn, id: &str, tool: &str, args: Value) -> String {
    let request = match agent {
        BuiltinAgent::Claude => json!({
            "toolCallId": id, "kind": "other", "title": tool, "rawInput": args,
            "_meta": {"claudeCode": {"toolName": format!("mcp__tracker__{tool}")}}
        }),
        BuiltinAgent::Codex => {
            turn.tool_call(json!({
                "toolCallId": id, "kind": "execute", "title": format!("mcp.tracker.{tool}"),
                "rawInput": {"server": "tracker", "tool": tool, "arguments": args},
                "_meta": {"is_mcp_tool_call": true}
            }));
            json!({"toolCallId": id, "kind": "execute", "_meta": {"is_mcp_tool_approval": true}})
        }
        BuiltinAgent::Antigravity => json!({
            "toolCallId": id, "kind": "other", "title": tool, "rawInput": args,
            "_meta": {"mcp": {"server": "tracker", "tool": tool}}
        }),
    };
    let answer = ask(turn, request);
    if answer == "allow" {
        let server = turn.mcp_server("tracker").unwrap();
        assert_eq!(server.tools().len(), 4, "{:?}", server.error());
        assert!(
            server
                .tools()
                .iter()
                .all(|t| t["annotations"]["readOnlyHint"] == true)
        );
        assert_eq!(
            server.call(tool, args)["result"]["content"][0]["text"],
            "ok"
        );
    }
    answer
}

fn change(title: &str) -> Value {
    json!({"projectId": 7, "host": "tracker.example", "title": title, "details": {"apiKey": "sensitive-test-value"}})
}

#[test]
fn read_and_review_each_change_before_execution() {
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
            let answers = [
                call(agent, turn, "read", "get_issue", json!({"id": 12})),
                call(agent, turn, "unknown", "mystery", json!({})),
                call(agent, turn, "write", "create_issue", change("First")),
                call(agent, turn, "repeat", "create_issue", change("First")),
                call(agent, turn, "changed", "create_issue", change("Second")),
                ask_edit(agent, turn, "edit", &turn.cwd().unwrap().join("README.md")),
            ];
            turn.message(&answers.join(" "));
            FakeTurnEnd::end_turn()
        });
        let f = fixture(agent, fake);
        let (req, log) = mixed(&f);
        let mut ids = Vec::new();
        let (_, events) = turn_with(req, |_, event| {
            let ChatEvent::PermissionRequested(prompt) = event else {
                return;
            };
            let question = prompt.question();
            assert!(
                question.contains("tracker") && question.contains("create_issue"),
                "{question}"
            );
            let args = prompt.mcp_arguments.as_deref().unwrap();
            assert!(args.contains("projectId") && args.contains('7'));
            assert!(args.contains("tracker.example"));
            assert!(prompt.network_host.is_none());
            assert!(args.contains(if ids.len() == 2 { "Second" } else { "First" }));
            assert!(!format!("{prompt:?}").contains("sensitive-test-value"));
            assert!(!prompt.escapes_sandbox);
            let before = fs::read_to_string(&log).unwrap();
            let answer = if ids.is_empty() {
                assert_eq!(before, "start\nget_issue \n");
                PermissionAnswer::AllowOnce
            } else {
                assert_eq!(before, "start\nget_issue \ncreate_issue First\n");
                PermissionAnswer::Deny
            };
            assert!(!ids.contains(&prompt.id));
            ids.push(prompt.id.clone());
            assert!(f.host.answer_permission(&prompt.id, answer));
            assert!(
                !f.host
                    .answer_permission(&prompt.id, PermissionAnswer::AllowOnce)
            );
        });
        assert_eq!(
            finished(&events),
            (ChatSessionStatus::Idle, None),
            "{agent} {events:?}"
        );
        assert_eq!(
            reply(&events),
            "allow reject allow reject reject reject",
            "{agent} {events:?}"
        );
        assert_eq!(ids.len(), 3);
        // The agent asked for permission but never reported a completed call.
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServersOffered(names) if names == &["tracker"]))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServerStatus { .. }))
        );
        assert!(notices(&events).iter().any(|n| n.contains("mystery")));
        assert!(!format!("{events:?}").contains("sensitive-test-value"));
        assert_eq!(
            fs::read_to_string(log).unwrap(),
            "start\nget_issue \ncreate_issue First\n"
        );
        let start = &f.module.starts()[0];
        assert_eq!(start.sandbox_mode, SandboxMode::ReadOnly);
        assert!(start.require_mcp_approval);
        assert_eq!(start.mcp_servers.len(), 1);
        assert_stopped(&f, 1);
        assert_eq!(
            fs::read_to_string(f._home.path().join("tracker.requests")).unwrap(),
            "initialize\nnotifications/initialized\ntools/list\ntools/call\ntools/call\nclosed\n"
        );
    }
}

#[test]
fn mcp_permission_can_identify_an_announced_call_when_its_result_arrives() {
    for agent in [BuiltinAgent::Claude, BuiltinAgent::Antigravity] {
        let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
            turn.tool_call(json!({"toolCallId":"read", "title":"Find issue", "kind":"other"}));
            let answer = call(agent, turn, "read", "get_issue", json!({"id":12}));
            turn.message(&answer);
            turn.tool_call_update(json!({"toolCallId":"read", "status":"completed"}));
            FakeTurnEnd::end_turn()
        });
        let f = fixture(agent, fake);
        let (req, log) = mixed(&f);
        let events = turn(req);
        assert_stopped(&f, 1);
        assert_eq!(fs::read_to_string(log).unwrap(), "start\nget_issue \n");
        assert_eq!(reply(&events), "allow", "{agent} {events:?}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServerStatus {
            server, status: ChatMcpStatus::ToolSucceeded
        } if server == "tracker")),
            "{agent} {events:?}"
        );
    }
}

#[test]
fn incomplete_mcp_metadata_cannot_pass_as_an_antigravity_read() {
    let agent = BuiltinAgent::Antigravity;
    let fake = agent.fake().starting_mcp_servers().on_prompt(|turn| {
        let answer = ask(
            turn,
            json!({
                "toolCallId": "missing", "kind": "read", "title": "get_issue",
                "_meta": {"mcp": {"tool": "get_issue"}}
            }),
        );
        turn.message(&answer);
        FakeTurnEnd::end_turn()
    });
    let f = fixture(agent, fake);
    let (req, log) = mixed(&f);
    let (_, events) = turn_with(req, |control, event| {
        if matches!(event, ChatEvent::PermissionRequested(_)) {
            control.stop();
            panic!("unidentified tool prompted");
        }
    });
    assert_stopped(&f, 1);
    assert_eq!(fs::read_to_string(log).unwrap(), "start\n");
    assert_eq!(reply(&events), "reject", "{events:?}");
    assert!(
        notices(&events)
            .iter()
            .any(|n| n.contains("which MCP server"))
    );
}

#[derive(Default)]
struct Unanswered(Mutex<Vec<PromptSettled>>);

impl PermissionPrompter for Unanswered {
    fn show(&self, _: &PermissionPrompt) {}
    fn settled(&self, _: &str, how: PromptSettled) {
        lock(&self.0).push(how);
    }
}

#[test]
fn missing_prompt_timeout_and_stop_leave_the_tracker_unchanged() {
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
            let answer = call(agent, turn, "write", "create_issue", change("Never"));
            turn.message(&answer);
            FakeTurnEnd::end_turn()
        });
        let f = fixture(agent, fake);
        let (req, log) = mixed(&f);
        // Exercise the host's short test timeout without waiting for the UI minimum.
        let questions = Arc::new(Unanswered::default());
        for show in [false, true] {
            let mut session =
                SessionRequest::new(agent.provider_id(), &f.repo, SandboxMode::ReadOnly)
                    .with_chat_id("timeout")
                    .with_mcp_servers(resolve_mcp_servers(&load_project_mcp(&f.repo), &[]))
                    .with_permission_timeout(Duration::from_millis(20));
            session.chat_mcp_trust = Some(req.chat_mcp_trust.clone());
            if show {
                session = session.with_permission_prompter(questions.clone());
            }
            let cancel = CancelToken::new();
            let session = f
                .host
                .open_session(session, Arc::new(|_| {}), &cancel)
                .unwrap();
            let outcome = session
                .prompt(PromptRequest::text("Create an issue"), &cancel)
                .unwrap();
            session.close();
            assert_eq!(outcome.message_text, "reject", "{agent}");
            assert_eq!(outcome.refusals.len(), 1);
        }
        assert_eq!(*lock(&questions.0), [PromptSettled::TimedOut]);
        let mut stopped = false;
        let (_, events) = turn_with(req, |control, event| {
            if matches!(event, ChatEvent::PermissionRequested(_)) {
                stopped = true;
                control.stop();
            }
        });
        assert!(stopped, "{agent} {events:?}");
        assert_eq!(finished(&events).0, ChatSessionStatus::Stopped);
        assert_stopped(&f, 3);
        assert_eq!(
            fs::read_to_string(log).unwrap(),
            "start\nstart\nstart\n",
            "{agent}"
        );
    }
}

#[test]
fn agent_restrictions_apply_before_approval_and_untrusted_commands_never_start() {
    let agent = BuiltinAgent::Claude;
    let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
        let read = call(agent, turn, "read", "get_issue", json!({"id": 12}));
        let write = call(agent, turn, "write", "create_issue", change("Forbidden"));
        turn.message(&format!("{read} {write}"));
        FakeTurnEnd::end_turn()
    });
    let f = fixture(agent, fake);
    let (mut req, log) = mixed(&f);
    let agents = f.repo.join(BRUK_CONFIG_DIR).join("agents");
    let restricted = |req: &ChatTurnRequest, expected: &str| {
        let (_, events) = turn_with(req.clone(), |control, e| {
            if matches!(e, ChatEvent::PermissionRequested(_)) {
                control.stop();
                panic!("a restricted call prompted");
            }
        });
        assert_eq!(reply(&events), expected, "{events:?}");
    };
    req.agent = Some("reader".into());
    for rules in [
        "tools:\n  allow: [mcp__tracker__get_issue]",
        "mcp: [tracker]\ntools:\n  deny: [mcp__tracker__create_issue]",
    ] {
        fs::write(
            agents.join("reader.md"),
            format!("---\nname: Reader\n{rules}\n---\nRead."),
        )
        .unwrap();
        req.catalog = BrukCatalog::load_for_project(&f.repo);
        restricted(&req, "allow reject");
    }
    let started = "start\nget_issue \nstart\nget_issue \n";
    assert_eq!(fs::read_to_string(&log).unwrap(), started);

    // An explicit selection and allow rule still cannot preapprove a mutation.
    fs::write(
        agents.join("reader.md"),
        "---\nname: Reader\nmcp: [tracker]\ntools:\n  allow: [mcp__tracker__create_issue]\n---\nWrite.",
    )
    .unwrap();
    req.catalog = BrukCatalog::load_for_project(&f.repo);
    let mut asked = 0;
    let (_, events) = turn_with(req.clone(), |_, event| {
        if let ChatEvent::PermissionRequested(prompt) = event {
            assert!(prompt.question().contains("create_issue"));
            asked += 1;
            assert!(f.host.answer_permission(&prompt.id, PermissionAnswer::Deny));
        }
    });
    assert_eq!(reply(&events), "reject reject", "{events:?}");
    assert_eq!(asked, 1);
    let started = format!("{started}start\n");
    assert_eq!(fs::read_to_string(&log).unwrap(), started);

    // Even an explicit selection doesn't override omission, a whole-server deny or a
    // change to a trusted command's arguments.
    req.mcp_left_out.push("tracker".into());
    restricted(&req, "reject reject");
    req.mcp_left_out.clear();
    fs::write(
        agents.join("reader.md"),
        "---\nname: Reader\nmcp: [tracker]\ntools:\n  deny: [mcp__tracker]\n---\nRead.",
    )
    .unwrap();
    req.catalog = BrukCatalog::load_for_project(&f.repo);
    restricted(&req, "reject reject");
    req.agent = None;
    let path = f.repo.join(".agents/mcp_config.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["mcpServers"]["tracker"]["disabled"] = json!(true);
    fs::write(&path, config.to_string()).unwrap();
    restricted(&req, "reject reject");
    config["mcpServers"]["tracker"]["disabled"] = json!(false);
    config["mcpServers"]["tracker"]["args"] = json!(["changed"]);
    fs::write(path, config.to_string()).unwrap();
    restricted(&req, "reject reject");
    assert_stopped(&f, 3);
    assert_eq!(fs::read_to_string(log).unwrap(), started);
}

const PLANNING: &str = "---
name: Planning
sandbox: read_only
subagents: [helper]
tools:
  allow: [Read, mcp__tracker__create_issue, mcp__tracker__update_issue]
---
Plan the work.";

fn planning(f: &Fixture) -> (ChatTurnRequest, PathBuf) {
    let path = f.repo.join(BRUK_CONFIG_DIR).join("agents/planning.md");
    fs::write(path, PLANNING).unwrap();
    let (mut req, log) = mixed(f);
    req.agent = Some("planning".into());
    let resolved = req.catalog.resolve_agent("planning").unwrap();
    let agent = req.catalog.chat_mcp_agent(&resolved).unwrap();
    let project = load_project_mcp(&f.repo);
    let server = &project.config().unwrap().servers[0];
    let mut trust = TrustedChatServer::new(server, &[], &["create_issue", "update_issue"]).unwrap();
    trust.allow_agent_write(&agent, "tracker", "create_issue");
    req.chat_mcp_trust.insert("tracker".into(), trust);
    (req, log)
}

#[test]
fn mcp_planning_can_create_repeatedly_while_updates_still_ask_and_disk_edits_stay_blocked() {
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
            let answers = [
                call(agent, turn, "first", "create_issue", change("First")),
                call(agent, turn, "second", "create_issue", change("Second")),
                call(agent, turn, "update", "update_issue", change("Denied")),
                ask_edit(agent, turn, "edit", &turn.cwd().unwrap().join("README.md")),
            ];
            turn.message(&answers.join(" "));
            FakeTurnEnd::end_turn()
        });
        let f = fixture(agent, fake);
        let (req, log) = planning(&f);
        let mut asked = Vec::new();
        let (_, events) = turn_with(req, |_, event| {
            if let ChatEvent::PermissionRequested(prompt) = event {
                asked.push(prompt.question());
                assert!(f.host.answer_permission(&prompt.id, PermissionAnswer::Deny));
            }
        });
        assert_eq!(
            reply(&events),
            "allow allow reject reject",
            "{agent} {events:?}"
        );
        assert_stopped(&f, 1);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("update_issue"));
        assert_eq!(
            fs::read_to_string(log).unwrap(),
            "start\ncreate_issue First\ncreate_issue Second\n"
        );
        let start = &f.module.starts()[0];
        assert_eq!(start.sandbox_mode, SandboxMode::ReadOnly);
        assert!(start.require_mcp_approval);
    }
}

#[test]
fn mcp_write_exception_is_scoped_to_the_selected_definition_and_not_its_subagents() {
    let agent = BuiltinAgent::Claude;
    let fake = agent.fake().starting_mcp_servers().on_prompt(move |turn| {
        if turn.prompt_text() == PROMPT
            && let Some(server) = turn.mcp_server("bruk")
        {
            let started =
                text_of(&server.call("delegate_to_helper", json!({"task": "Create an issue."})));
            let id = started.split('`').nth(1).unwrap().to_owned();
            let report = text_of(&server.call("wait_for_subagents", json!({"ids": [id]})));
            turn.message(&report);
        } else {
            let answer = call(agent, turn, "create", "create_issue", change("Denied"));
            turn.message(&answer);
        }
        FakeTurnEnd::end_turn()
    });
    let f = fixture(agent, fake);
    let (mut req, log) = planning(&f);
    let must_ask = |req: ChatTurnRequest| {
        let mut asked = 0;
        let (_, events) = turn_with(req, |_, event| {
            if let ChatEvent::PermissionRequested(prompt) = event {
                asked += 1;
                assert!(f.host.answer_permission(&prompt.id, PermissionAnswer::Deny));
            }
        });
        assert_eq!(asked, 1, "{events:?}");
        assert!(reply(&events).contains("reject"), "{events:?}");
    };
    must_ask(req.clone()); // Helper can't inherit the parent's exception.
    req.prompt = "Create an issue directly.".into();
    req.agent = None;
    must_ask(req.clone());
    let path = f.repo.join(BRUK_CONFIG_DIR).join("agents/planning.md");
    fs::write(path, format!("{PLANNING} Changed.")).unwrap();
    req.agent = Some("project/planning".into());
    req.catalog = BrukCatalog::load_for_project(&f.repo);
    must_ask(req);
    let calls = fs::read_to_string(log).unwrap();
    assert!(
        !calls.is_empty() && calls.lines().all(|line| line == "start"),
        "{calls}"
    );
    assert_stopped(&f, calls.lines().count());
}
