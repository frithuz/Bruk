//! Bruk's own agent modules in chats end to end (BRUK-74): each chat turn runs through the module
//! crate of Claude, Codex or Antigravity itself, adapter and all, loaded into a real module host,
//! with the fake ACP agent standing in for the agent the module installs
//! ([`factory_modules::testing`]). Each agent in each sandbox mode: the mode its session runs in
//! and how its permission requests are answered, the read-only copy Antigravity works in,
//! attachments, messages sent mid-turn (steering Claude and Codex, queued for Antigravity), Stop,
//! quitting mid-turn, reopening a chat with its model, effort and mode, an MCP server that fails
//! to start, subagents, a turn that changes the agent's settings, an agent found signed out, a turn
//! that fails however its agent reports it, and the tokens and cost a turn reports.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use factory_acp::{
    sandbox::{antigravity, claude::ClaudeSandbox, codex},
    testing::{FakeAcpAgent, FakeTurn, FakeTurnEnd},
};
use factory_chat::{
    ChatAttachment, ChatAttachmentUpload, ChatEvent, ChatMcpStatus, ChatSession, ChatSessionStatus,
    ChatTurnControl, ChatTurnRequest, ChatWorktreeSetup, UsageCount, spawn_chat_turn,
};
use factory_config::SandboxNetworkPolicy;
use factory_module_api::agent::{SandboxMode, ToolPolicy};
use factory_modules::{
    AgentModules, McpRelay, ModuleHost, ModuleHostConfig, ModuleHostSlot, SubagentSettings,
    testing::{BuiltinAgent, ModuleUnderTest},
};
use factory_secrets::{MemoryStore, SecretResolver, SecretsMetadataSnapshot};
use factory_types::ProjectSandboxMode;
use factory_workflows::definitions::{BRUK_CONFIG_DIR, BrukCatalog};
use secrecy::SecretString;
use serde_json::{Value, json};

const RELAY: &str = env!("CARGO_BIN_EXE_chat-mcp-relay");

const MODES: [ProjectSandboxMode; 3] = [
    ProjectSandboxMode::ReadOnly,
    ProjectSandboxMode::WorkspaceWrite,
    ProjectSandboxMode::FullAccess,
];

const PROMPT: &str = "Look into it.";

/// What a turn uses.
const TOKENS: u64 = 1050;

fn usage() -> Value {
    json!({ "inputTokens": 1000, "outputTokens": 50, "totalTokens": TOKENS })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

/// The chats' agents: Lead, which declares Helper, a read-only subagent, and Lister, which names
/// the project's `docs` server.
const AGENT_FILES: [(&str, &str); 3] = [
    (
        "lead",
        "---\nname: Lead\ndescription: Leads.\nsubagents: [helper]\nskills: [minimal-diffs]\n---\nYou lead.\n",
    ),
    (
        "helper",
        "---\nname: Helper\ndescription: Helps.\nsandbox: read_only\ninclude_repo_instructions: false\nskills: [minimal-diffs]\n---\nYou help.\n",
    ),
    (
        "lister",
        "---\nname: Lister\ndescription: Lists.\nmcp: [docs]\n---\nYou list.\n",
    ),
];

struct Fixture {
    _home: tempfile::TempDir,
    repo: PathBuf,
    host: Arc<ModuleHost>,
    module: ModuleUnderTest,
}

/// A repository with the agents of [`AGENT_FILES`] and a project MCP file with `docs`, and a host
/// with `agent`'s module starting `fake`.
fn fixture(agent: BuiltinAgent, fake: FakeAcpAgent) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    for (id, text) in AGENT_FILES {
        fs::write(agents.join(format!("{id}.md")), text).unwrap();
    }
    fs::create_dir_all(repo.join(".agents")).unwrap();
    fs::write(
        repo.join(".agents").join("mcp_config.json"),
        r#"{ "mcpServers": { "docs": { "command": "docs-mcp" } } }"#,
    )
    .unwrap();
    fs::write(repo.join("README.md"), "# Repo\n").unwrap();
    git(&repo, &["init", "--quiet", "--initial-branch=main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "init"]);
    let module = ModuleUnderTest::new(agent, fake);
    let config = ModuleHostConfig::new(home.path().join("modules"))
        .with_mcp_relay(McpRelay::new(RELAY, Vec::<String>::new()));
    let host = ModuleHost::start(config, vec![module.module()]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    Fixture {
        _home: home,
        repo,
        host: Arc::new(host),
        module,
    }
}

impl Fixture {
    fn agent(&self) -> BuiltinAgent {
        self.module.agent()
    }

    fn fake(&self) -> &FakeAcpAgent {
        self.module.fake()
    }

    /// A chat turn with no Bruk agent of its own in the project's checkout, in `sandbox`.
    fn request(&self, sandbox: ProjectSandboxMode) -> ChatTurnRequest {
        let provider = self.agent().provider_id();
        ChatTurnRequest {
            account: None,
            session_id: "chat-modules".to_owned(),
            project_id: 7,
            provider: provider.clone(),
            agent: None,
            model: None,
            reasoning_effort: None,
            sandbox,
            resume_session_id: None,
            resume_via_module: false,
            prompt: PROMPT.to_owned(),
            attachments: Vec::new(),
            working_dir: self.repo.clone(),
            worktree: None,
            runtime_dir: self
                .repo
                .parent()
                .unwrap()
                .join("chats")
                .join("chat-modules"),
            catalog: BrukCatalog::load_for_project(&self.repo),
            project_model_override: None,
            project_env: BTreeMap::new(),
            command_path: factory_types::CommandPath::Bruk,
            secret_resolver: None,
            secrets_cache: None,
            agent_modules: AgentModules::new(
                ModuleHostSlot::running(Arc::clone(&self.host)),
                [provider],
            ),
            chat_mcp_trust: Default::default(),
            mcp_left_out: Vec::new(),
            sandbox_network: SandboxNetworkPolicy::default(),
            subagents: SubagentSettings::default(),
            quiet_timeout: None,
        }
    }
}

/// Collects a chat turn's events until it finishes, calling `on_event` with each as it arrives,
/// and returns its control too.
fn turn_with(
    req: ChatTurnRequest,
    mut on_event: impl FnMut(&ChatTurnControl, &ChatEvent),
) -> (ChatTurnControl, Vec<ChatEvent>) {
    let (control, rx) = spawn_chat_turn(req);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut events = Vec::new();
    loop {
        let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(event) => event,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                control.stop();
                panic!("the turn didn't finish within 60s: {events:#?}");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        on_event(&control, &event);
        let done = matches!(event, ChatEvent::TurnFinished { .. });
        events.push(event);
        if done {
            break;
        }
    }
    (control, events)
}

fn turn(req: ChatTurnRequest) -> Vec<ChatEvent> {
    turn_with(req, |_, _| {}).1
}

fn finished(events: &[ChatEvent]) -> (ChatSessionStatus, Option<String>) {
    events
        .iter()
        .find_map(|event| match event {
            ChatEvent::TurnFinished { status, error } => Some((*status, error.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the turn didn't finish: {events:#?}"))
}

/// The agent's whole reply: its finished blocks.
fn reply(events: &[ChatEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::AssistantMessage { text } => Some(text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

fn notices(events: &[ChatEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Notice { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The turn's tokens and cost, as its usage events add them up.
fn turn_usage(events: &[ChatEvent]) -> (u64, u64, bool) {
    let mut tokens = 0;
    let mut cost = 0;
    let mut unreported = false;
    for event in events {
        if let ChatEvent::Usage {
            tokens: UsageCount::Turn(used),
            cost_micros,
            cost_unreported,
            ..
        } = event
        {
            tokens += used;
            if let UsageCount::Turn(spent) = cost_micros {
                cost += spent;
            }
            unreported |= cost_unreported;
        }
    }
    (tokens, cost, unreported)
}

/// The agent's session id, as the turn reported it.
fn provider_session(events: &[ChatEvent]) -> String {
    events
        .iter()
        .find_map(|event| match event {
            ChatEvent::ProviderSessionStarted { session_id, .. } => Some(session_id.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no session: {events:#?}"))
}

fn agent_mode(agent: BuiltinAgent, mode: SandboxMode, lists: &ToolPolicy) -> &'static str {
    match agent {
        BuiltinAgent::Claude => ClaudeSandbox::new(true).session_mode(mode, lists),
        BuiltinAgent::Codex => codex::session_mode(mode),
        BuiltinAgent::Antigravity => antigravity::session_mode(mode),
    }
}

fn ask(turn: &FakeTurn, call: Value) -> String {
    turn.request_permission(
        call,
        json!([
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
        ]),
    )
    .unwrap_or_else(|| "-".to_owned())
}

/// Asks to edit `path` as `agent` does.
fn ask_edit(agent: BuiltinAgent, turn: &FakeTurn, id: &str, path: &Path) -> String {
    let path = path.display().to_string();
    let mut call = json!({
        "toolCallId": id, "title": format!("Edit {path}"), "kind": "edit",
        "locations": [{ "path": path }],
    });
    if agent == BuiltinAgent::Claude {
        call["rawInput"] = json!({ "file_path": path, "old_string": "a", "new_string": "b" });
        call["_meta"] = json!({ "claudeCode": { "toolName": "Edit" } });
    }
    ask(turn, call)
}

/// Asks to run a command outside the agent's sandbox as `agent` does.
fn ask_command(agent: BuiltinAgent, turn: &FakeTurn, id: &str, command: &str) -> String {
    let mut call = json!({
        "toolCallId": id, "title": command, "kind": "execute",
        "rawInput": { "command": command },
    });
    if agent == BuiltinAgent::Claude {
        call["rawInput"]["dangerouslyDisableSandbox"] = json!(true);
        call["_meta"] = json!({ "claudeCode": { "toolName": "Bash" } });
    }
    ask(turn, call)
}

fn report_cost(agent: BuiltinAgent, turn: &FakeTurn) {
    if agent == BuiltinAgent::Claude {
        turn.add_cost(0.025, 1_000, 200_000);
    } else {
        turn.context(1_000, 200_000);
    }
}

/// Something a test or a fake agent's turn says has happened, which the other waits for.
#[derive(Default)]
struct Flag {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Flag {
    fn set(&self) {
        *lock(&self.set) = true;
        self.changed.notify_all();
    }

    fn is_set(&self) -> bool {
        *lock(&self.set)
    }

    /// Waits up to 20 seconds for the flag to be set, and says whether it was.
    fn wait(&self) -> bool {
        let (set, _) = self
            .changed
            .wait_timeout_while(lock(&self.set), Duration::from_secs(20), |set| !*set)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *set
    }
}

// ---- Repository skills -----------------------------------------------------------------------

fn system_prompt(agent: BuiltinAgent, open: &Value) -> &str {
    let text = match agent {
        BuiltinAgent::Antigravity => &open["_meta"]["antigravity"]["systemPrompt"]["append"],
        _ => &open["systemPrompt"]["content"][0]["text"],
    };
    text.as_str().unwrap_or_default()
}

const COMMIT_SKILL: &str = ".agents/skills/commit/SKILL.md";

fn write_skill(dir: &Path, name: &str, description: &str) {
    let dir = dir.join(name);
    fs::create_dir_all(&dir).unwrap();
    let text = format!(
        "---\nname: {name}\ndescription: {description}\n---\nCheck the diff. Use <area>: <summary>."
    );
    fs::write(dir.join("SKILL.md"), text).unwrap();
}

fn commit_fixture(agent: BuiltinAgent) -> Fixture {
    let f = fixture(
        agent,
        agent.fake().on_prompt(|turn| {
            turn.message("Ready.");
            FakeTurnEnd::end_turn()
        }),
    );
    write_skill(
        &f.repo.join(".agents/skills"),
        "commit",
        ">-\n  Create a local commit\n  or draft a message.",
    );
    git(&f.repo, &["add", COMMIT_SKILL]);
    git(&f.repo, &["commit", "--quiet", "-m", "Add commit skill"]);
    f
}

#[test]
fn each_agent_gets_only_the_chats_repository_skills_when_enabled() {
    for agent in BuiltinAgent::ALL {
        let f = commit_fixture(agent);
        let home = f._home.path();
        write_skill(
            &home.join(".agents/skills"),
            "personal",
            "Private procedure.",
        );
        write_skill(
            &f.repo.join("skills/system"),
            "bundled",
            "Provider procedure.",
        );
        fs::write(f.repo.join("README.md"), "# Project\n").unwrap();

        for named in [None, Some("lead"), Some("helper")] {
            let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
            req.agent = named.map(str::to_owned);
            req.prompt = "Commit that to the main branch.".to_owned();
            req.project_env
                .insert("HOME".into(), home.display().to_string());
            let events = turn(req);
            assert_eq!(
                finished(&events).0,
                ChatSessionStatus::Idle,
                "{agent} {events:#?}"
            );
            let open = f.fake().received("session/new").pop().unwrap();
            let prompt = system_prompt(agent, &open);
            assert!(
                !prompt.contains("personal") && !prompt.contains("bundled"),
                "{agent} {prompt}"
            );
            assert!(!prompt.contains("Check the diff."));
            assert_eq!(prompt.contains("## Skill: Minimal Diffs"), named.is_some());
            if named == Some("helper") {
                assert!(prompt.contains("You help."));
                assert!(
                    !prompt.contains(COMMIT_SKILL) && !prompt.contains("Create a local commit")
                );
            } else {
                assert_eq!(prompt.matches(COMMIT_SKILL).count(), 1, "{agent} {prompt}");
                assert!(prompt.contains("Create a local commit or draft a message."));
                assert!(prompt.contains("first read its SKILL.md"));
                let cwd = Path::new(open["cwd"].as_str().unwrap());
                assert!(
                    fs::read_to_string(cwd.join(COMMIT_SKILL))
                        .unwrap()
                        .contains("<area>: <summary>")
                );
                if named.is_some() {
                    assert!(prompt.contains("You lead."));
                }
            }
        }
    }
}

#[test]
fn each_agent_refreshes_skills_from_the_chats_worktree_when_reopened() {
    for agent in BuiltinAgent::ALL {
        let f = commit_fixture(agent);

        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        req.working_dir = req.runtime_dir.join("worktree");
        req.worktree = Some(ChatWorktreeSetup {
            project_root: f.repo.clone(),
            path: req.working_dir.clone(),
            branch: "agent/chat".to_owned(),
        });
        let events = turn(req.clone());
        assert_eq!(
            finished(&events).0,
            ChatSessionStatus::Idle,
            "{agent} {events:#?}"
        );
        assert!(
            system_prompt(agent, &f.fake().received("session/new")[0])
                .contains("Create a local commit")
        );

        write_skill(
            &req.working_dir.join(".agents/skills"),
            "commit",
            "Worktree changes.",
        );
        req.resume_session_id = Some(provider_session(&events));
        req.resume_via_module = true;
        let events = turn(req);
        assert_eq!(
            finished(&events).0,
            ChatSessionStatus::Idle,
            "{agent} {events:#?}"
        );
        let opened = f
            .fake()
            .received("session/resume")
            .pop()
            .or_else(|| f.fake().received("session/load").pop())
            .unwrap();
        let prompt = system_prompt(agent, &opened);
        assert!(
            prompt.contains("Worktree changes.") && !prompt.contains("Create a local commit"),
            "{agent} {prompt}"
        );
    }
}

// ---- Modes and policy ------------------------------------------------------------------------

/// Every agent in every sandbox mode answers a chat turn in the agent's own mode for it, with what
/// it asks answered as the mode says, and read-only Antigravity in a throwaway copy, so what it
/// writes never reaches the checkout. The turn counts its tokens and the cost Claude reports, and
/// says the others reported none.
#[test]
fn each_agent_answers_a_chat_turn_in_each_sandbox_mode_through_its_module() {
    for agent in BuiltinAgent::ALL {
        let worked_in: Arc<Mutex<Vec<PathBuf>>> = Arc::default();
        let fake = agent.fake().on_prompt({
            let worked_in = Arc::clone(&worked_in);
            move |turn| {
                let cwd = turn.cwd().expect("the session has a working directory");
                lock(&worked_in).push(cwd.clone());
                if agent == BuiltinAgent::Antigravity {
                    fs::write(cwd.join("unasked.txt"), "written without asking\n").unwrap();
                }
                let inside = ask_edit(agent, turn, "e1", &cwd.join("src/main.rs"));
                let outside = ask_edit(agent, turn, "e2", Path::new("/etc/hosts"));
                let command = ask_command(agent, turn, "c1", "curl https://example.com");
                report_cost(agent, turn);
                turn.message(&format!(
                    "inside={inside} outside={outside} command={command}"
                ));
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        for mode in MODES {
            let events = turn(f.request(mode));
            let (status, error) = finished(&events);
            assert_eq!(
                status,
                ChatSessionStatus::Idle,
                "{agent} {mode:?} {error:?} {:#?}",
                notices(&events)
            );
            let session = provider_session(&events);
            let expected_mode = agent_mode(
                agent,
                factory_modules::sandbox_mode(mode),
                &ToolPolicy::default(),
            );
            assert_eq!(
                f.fake().session_option(&session, "mode"),
                Some(json!(expected_mode)),
                "{agent} {mode:?}"
            );
            let expected = match mode {
                ProjectSandboxMode::ReadOnly => "inside=reject outside=reject command=reject",
                ProjectSandboxMode::WorkspaceWrite => "inside=allow outside=reject command=reject",
                ProjectSandboxMode::FullAccess => "inside=allow outside=allow command=allow",
            };
            assert_eq!(reply(&events), expected, "{agent} {mode:?}");
            let refused = notices(&events)
                .iter()
                .filter(|notice| notice.starts_with("Bruk refused"))
                .count();
            assert_eq!(
                refused,
                expected.matches("=reject").count(),
                "{agent} {mode:?} {:#?}",
                notices(&events)
            );
            let (tokens, cost, unreported) = turn_usage(&events);
            assert_eq!(tokens, TOKENS, "{agent} {mode:?}");
            if agent == BuiltinAgent::Claude {
                assert_eq!((cost, unreported), (25_000, false), "{agent} {mode:?}");
            } else {
                assert_eq!((cost, unreported), (0, true), "{agent} {mode:?}");
            }
            let cwd = lock(&worked_in).last().cloned().unwrap();
            let in_copy =
                agent == BuiltinAgent::Antigravity && mode == ProjectSandboxMode::ReadOnly;
            assert_eq!(
                cwd.canonicalize().ok() != f.repo.canonicalize().ok(),
                in_copy,
                "{agent} {mode:?}: {}",
                cwd.display()
            );
            if in_copy {
                assert!(!f.repo.join("unasked.txt").exists(), "{agent}");
                // The turn closed its session, and with it the copy, before it finished.
                assert!(!cwd.exists(), "{agent}: the copy is gone");
            } else if agent == BuiltinAgent::Antigravity {
                fs::remove_file(f.repo.join("unasked.txt")).unwrap();
            }
        }
    }
}

// ---- Attachments -----------------------------------------------------------------------------

/// A chat's attachments reach each agent in its prompt: an image as an image, and a text file's
/// contents embedded, since all three take both.
#[test]
fn attachments_reach_each_agent_in_its_prompt() {
    for agent in BuiltinAgent::ALL {
        let f = fixture(
            agent,
            agent.fake().on_prompt(|turn| {
                turn.message("I see them.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }),
        );
        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        let sources = f.repo.parent().unwrap().join("downloads");
        fs::create_dir_all(&sources).unwrap();
        let attach = |name: &str, mime: &str, bytes: &[u8]| {
            let source = sources.join(name);
            fs::write(&source, bytes).unwrap();
            ChatAttachmentUpload {
                source,
                attachment: ChatAttachment {
                    name: name.to_owned(),
                    path: req.runtime_dir.join("attachments").join(name),
                    mime_type: mime.to_owned(),
                    size_bytes: bytes.len() as u64,
                },
            }
        };
        let image = attach("shot.png", "image/png", b"\x89PNG fake");
        let log = attach("build.log", "text/plain", b"error: nope\n");
        req.attachments = vec![image, log];
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
        let prompt = f.fake().received("session/prompt").pop().unwrap()["prompt"].clone();
        let blocks = prompt.as_array().unwrap();
        assert!(
            blocks
                .iter()
                .any(|block| block["type"] == "image" && block["mimeType"] == "image/png"),
            "{agent} {prompt}"
        );
        assert!(
            blocks
                .iter()
                .any(|block| block["type"] == "resource"
                    && block["resource"]["text"] == "error: nope\n"),
            "{agent} {prompt}"
        );
    }
}

// ---- Messages mid-turn and Stop --------------------------------------------------------------

/// A message sent while a turn runs steers Claude's and Codex's turn, which carries on with it;
/// Antigravity can't be steered, so the message waits for the next turn.
#[test]
fn a_message_mid_turn_steers_claude_and_codex_and_waits_for_antigravity() {
    for agent in BuiltinAgent::ALL {
        let steerable = agent != BuiltinAgent::Antigravity;
        let pushed = Arc::new(Flag::default());
        let fake = agent.fake().on_prompt({
            let pushed = Arc::clone(&pushed);
            move |turn| {
                turn.message("Working on it.");
                if steerable {
                    let steered = turn
                        .wait_for_steering(Duration::from_secs(20))
                        .unwrap_or_default();
                    turn.message(&format!(" Also: {steered}"));
                } else {
                    assert!(pushed.wait(), "the message was never sent");
                }
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let (control, events) = turn_with(
            f.request(ProjectSandboxMode::WorkspaceWrite),
            |control, event| {
                if matches!(event, ChatEvent::ProviderSessionStarted { .. }) && !pushed.is_set() {
                    assert!(control.push_message("check the tests too"));
                    pushed.set();
                }
            },
        );
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
        let steered = events.iter().any(
            |event| matches!(event, ChatEvent::Steered { text } if text == "check the tests too"),
        );
        assert_eq!(steered, steerable, "{agent} {events:#?}");
        if steerable {
            assert!(
                reply(&events).contains("Also: check the tests too"),
                "{agent}"
            );
            assert!(control.take_messages().is_empty(), "{agent}");
        } else {
            assert_eq!(control.take_messages(), ["check the tests too"]);
        }
        assert_eq!(f.fake().received("session/prompt").len(), 1, "{agent}");
    }
}

/// Stop ends each agent's chat turn through its module: its turn is cancelled.
#[test]
fn stop_ends_each_agents_chat_turn() {
    for agent in BuiltinAgent::ALL {
        let started = Arc::new(Flag::default());
        let fake = agent.fake().on_prompt({
            let started = Arc::clone(&started);
            move |turn| {
                turn.message("Thinking hard.");
                started.set();
                turn.wait_for_cancel(Duration::from_secs(20));
                FakeTurnEnd::cancelled().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let begun = Instant::now();
        let (_, events) = turn_with(
            f.request(ProjectSandboxMode::WorkspaceWrite),
            |control, event| {
                if matches!(event, ChatEvent::TurnStarted) {
                    let control = control.clone();
                    let started = Arc::clone(&started);
                    thread::spawn(move || {
                        if started.wait() {
                            control.stop();
                        }
                    });
                }
            },
        );
        let (status, _) = finished(&events);
        assert_ne!(status, ChatSessionStatus::Running, "{agent}");
        assert!(begun.elapsed() < Duration::from_secs(10), "{agent}");
        assert_eq!(f.fake().received("session/cancel").len(), 1, "{agent}");
    }
}

/// Quitting mid-turn, as Bruk does (every turn asked to stop, then every session closed), ends
/// each agent's chat turn, and closes its session where the agent can close one.
#[test]
fn quitting_mid_turn_ends_each_agents_chat_session() {
    for agent in BuiltinAgent::ALL {
        let started = Arc::new(Flag::default());
        let session: Arc<Mutex<String>> = Arc::default();
        let fake = agent.fake().on_prompt({
            let started = Arc::clone(&started);
            let session = Arc::clone(&session);
            move |turn| {
                *lock(&session) = turn.session_id().to_owned();
                turn.message("Thinking hard.");
                started.set();
                turn.wait_for_cancel(Duration::from_secs(20));
                FakeTurnEnd::cancelled().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        // TurnFinished can arrive while shutdown is still closing the session.
        let events = thread::scope(|scope| {
            scope.spawn(|| {
                assert!(started.wait(), "{agent} never started the prompt");
                f.host.cancel_all_sessions();
                f.host.shutdown();
            });
            turn(f.request(ProjectSandboxMode::WorkspaceWrite))
        });
        let (status, _) = finished(&events);
        assert_ne!(status, ChatSessionStatus::Idle, "{agent}");
        let session = lock(&session).clone();
        assert!(
            f.fake()
                .received("session/cancel")
                .iter()
                .any(|params| params["sessionId"] == session),
            "{agent}"
        );
        let closed = f
            .fake()
            .received("session/close")
            .iter()
            .any(|params| params["sessionId"] == session);
        assert!(closed, "{agent} should close the active session");
    }
}

// ---- Reopening -------------------------------------------------------------------------------

/// A chat's next turn reopens the agent's session rather than opening a new one, and puts its
/// model, effort and mode back, whatever the agent reopened it in.
#[test]
fn a_reopened_chat_keeps_its_model_effort_and_mode_on_each_agent() {
    for agent in BuiltinAgent::ALL {
        let f = fixture(
            agent,
            agent.fake().on_prompt(|turn| {
                turn.message("Done.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }),
        );
        let (model_id, models) = agent.models();
        let (effort_id, efforts) = agent.efforts();
        let mut req = f.request(ProjectSandboxMode::ReadOnly);
        req.model = Some(models[1].to_owned());
        req.reasoning_effort = Some(efforts[2].to_owned());
        let events = turn(req.clone());
        assert_eq!(finished(&events).0, ChatSessionStatus::Idle, "{agent}");
        let session = provider_session(&events);

        req.resume_session_id = Some(session.clone());
        req.resume_via_module = true;
        req.prompt = "And again.".to_owned();
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
        assert_eq!(f.fake().received("session/new").len(), 1, "{agent}");
        let reopened =
            f.fake().received("session/resume").len() + f.fake().received("session/load").len();
        assert_eq!(reopened, 1, "{agent}");
        assert_eq!(
            f.fake().received("session/prompt").last().unwrap()["sessionId"],
            json!(session),
            "{agent}"
        );
        assert_eq!(
            f.fake().session_option(&session, model_id),
            Some(json!(models[1])),
            "{agent}"
        );
        assert_eq!(
            f.fake().session_option(&session, effort_id),
            Some(json!(efforts[2])),
            "{agent}"
        );
        assert_eq!(
            f.fake().session_option(&session, "mode"),
            Some(json!(agent_mode(
                agent,
                SandboxMode::ReadOnly,
                &ToolPolicy::default()
            ))),
            "{agent}"
        );
    }
}

// ---- MCP servers ------------------------------------------------------------------------------

#[path = "agent_modules/read_only_mcp.rs"]
mod read_only_mcp;

#[test]
fn mcp_calls_with_generic_titles_use_each_agents_tool_metadata() {
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().on_prompt(move |turn| {
            let meta = match agent {
                BuiltinAgent::Claude => json!({"claudeCode":{"toolName":"mcp__docs__find"}}),
                BuiltinAgent::Codex => json!({"is_mcp_tool_call":true}),
                BuiltinAgent::Antigravity => json!({"mcp":{"server":"docs","tool":"find"}}),
            };
            turn.tool_call(json!({
                "toolCallId":"find", "kind":"other", "title":"Find",
                "rawInput":{"server":"docs","tool":"find","arguments":{"query":"private"}},
                "_meta":meta, "status":"in_progress"
            }));
            turn.tool_call_update(json!({"toolCallId":"find","status":"completed"}));
            FakeTurnEnd::end_turn()
        });
        let f = fixture(agent, fake);
        let events = turn(f.request(ProjectSandboxMode::WorkspaceWrite));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServerStatus {
            server, status: ChatMcpStatus::ToolSucceeded
        } if server == "docs")),
            "{agent} {events:#?}"
        );
    }
}

/// How `agent` tells Bruk the project's `docs` server failed to start, on a session's first
/// turn: Claude with a notice, Codex with a failed `mcp__docs__startup` tool call, and Antigravity
/// with a reply of its own, its turn ending as usual. Returns whether the turn waits to be stopped.
fn report_docs_failed(agent: BuiltinAgent, turn: &mut FakeTurn) -> bool {
    match agent {
        BuiltinAgent::Claude => {
            turn.notice("warning", "MCP server \"docs\" failed to start");
            true
        }
        BuiltinAgent::Codex => {
            turn.update(json!({
                "sessionUpdate": "tool_call", "toolCallId": "mcp_startup.docs",
                "title": "mcp__docs__startup", "status": "failed",
                "content": [{ "type": "content",
                    "content": { "type": "text", "text": "The docs server timed out" } }],
            }));
            true
        }
        BuiltinAgent::Antigravity => {
            turn.message(
                "The MCP server 'docs' failed to initialize: docs_mcp: connection closed: calling \"initialize\": EOF. Fix the MCP server, or remove it from your configuration and start a new session, to continue.",
            );
            false
        }
    }
}

/// A server the chat's agent names that each agent says failed to start stops the chat's turn,
/// naming it, and the next turn started without it (Start Without It) gets an answer.
#[test]
fn a_server_that_fails_to_start_fails_each_agents_turn_until_its_left_out() {
    for agent in BuiltinAgent::ALL {
        let turns = Arc::new(AtomicU32::new(0));
        let fake = agent.fake().on_prompt({
            let turns = Arc::clone(&turns);
            move |turn| {
                if turns.fetch_add(1, Ordering::SeqCst) == 0 {
                    if report_docs_failed(agent, turn) {
                        turn.wait_for_cancel(Duration::from_secs(10));
                        return FakeTurnEnd::cancelled();
                    }
                    return FakeTurnEnd::end_turn();
                }
                turn.message("Answered without docs.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(agent, fake);
        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        req.agent = Some("lister".to_owned());
        let events = turn(req.clone());
        let (status, _) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Failed, "{agent} {events:#?}");
        // Claude's and Codex's turns, which go on after the failure, are stopped at once
        // (Antigravity's ends by itself).
        if agent != BuiltinAgent::Antigravity {
            assert_eq!(
                f.fake().received("session/cancel").len(),
                1,
                "{agent}: stopped at once"
            );
        }
        let failed: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::McpServerFailed(problem) => problem.server.clone(),
                _ => None,
            })
            .collect();
        assert_eq!(failed, ["docs"], "{agent} {events:#?}");

        req.mcp_left_out = vec!["docs".to_owned()];
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
        assert!(reply(&events).contains("Answered without docs."), "{agent}");
        let servers: Vec<Vec<String>> = f
            .module
            .starts()
            .iter()
            .map(|start| start.mcp_servers.iter().map(|s| s.name.clone()).collect())
            .collect();
        assert_eq!(servers.first(), Some(&vec!["docs".to_owned()]), "{agent}");
        assert_eq!(servers.last(), Some(&Vec::new()), "{agent}");
    }
}

// ---- Subagents, settings changes and sign-outs -------------------------------------------------

fn text_of(answer: &Value) -> String {
    answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Each agent's chat hands work to its subagent through Bruk's own MCP server and gets its report
/// (BRUK-112), the subagent read-only in a session of its own.
#[test]
fn each_agents_chat_hands_work_to_its_subagent() {
    use factory_modules::telemetry::{Operation, Record, Role};
    for agent in BuiltinAgent::ALL {
        let fake = agent.fake().starting_mcp_servers().on_prompt(|turn| {
            let responses = |n| json!({
                "inputTokens": 70*n, "cachedReadTokens": 30*n, "outputTokens": 20*n, "totalTokens": 120*n
            });
            if turn.prompt_text() != PROMPT {
                // Even when the child reports success on a server offered to the parent,
                // the parent's access remains unconfirmed.
                turn.tool_call(json!({
                    "toolCallId":"child", "title":"mcp__docs__read", "status":"completed"
                }));
                turn.message(&format!("done: {}", turn.prompt_text()));
                return FakeTurnEnd::end_turn().with_usage(responses(1));
            }
            let server = turn.mcp_server("bruk").expect("the chat has Bruk's server");
            let started =
                text_of(&server.call("delegate_to_helper", json!({ "task": "Count the files." })));
            let id = started.split('`').nth(1).unwrap_or_default().to_owned();
            let report = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
            turn.message(&report);
            FakeTurnEnd::end_turn().with_usage(responses(3))
        });
        let f = fixture(agent, fake);
        write_skill(
            &f.repo.join(".agents/skills"),
            "review",
            "Review the change.",
        );
        git(&f.repo, &["add", ".agents/skills"]);
        git(&f.repo, &["commit", "--quiet", "-m", "Add review skill"]);
        let sink = f.host.telemetry.record("accounting");
        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        req.agent = Some("lead".to_owned());
        let events = turn(req);
        let (status, error) = finished(&events);
        assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
        let reply = reply(&events);
        assert!(
            reply
                .contains("## Report from `helper-1` (Helper, finished)\n\ndone: Count the files."),
            "{agent} {reply}"
        );
        let starts = f.module.starts();
        let [chat, child] = starts.as_slice() else {
            panic!("{agent}: {} sessions", starts.len());
        };
        assert!(chat.bruk_mcp_server.is_some(), "{agent}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServersOffered(names) if names == &["docs"]))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ChatEvent::McpServerStatus { .. }))
        );
        let chat_prompt = chat.system_instructions.as_deref().unwrap();
        let child_prompt = child.system_instructions.as_deref().unwrap();
        assert!(chat_prompt.contains("Review the change."));
        assert!(!child_prompt.contains("Review the change."));
        assert!(child_prompt.contains("## Skill: Minimal Diffs"));
        assert_eq!(child.sandbox_mode, SandboxMode::ReadOnly, "{agent}");
        assert!(child.bruk_mcp_server.is_none(), "{agent}");
        // Dashboard events include the helper. Only the two independent
        // turns contribute to the metric, never the enclosing chat.
        assert_eq!(turn_usage(&events).0, 480, "{agent}");
        let spans = sink.spans();
        let mut turns = spans.iter().filter(|s| s.operation == Operation::Turn);
        for (role, expected) in [(Role::Child, 120), (Role::Lead, 360)] {
            let turn = turns.next().unwrap();
            assert_eq!(turn.fields.role, Some(role), "{agent}");
            assert_eq!(turn.fields.usage.as_ref().unwrap().total_tokens(), expected);
        }
        assert!(turns.next().is_none());
        let measured: f64 = sink
            .records()
            .iter()
            .filter_map(|record| match record {
                Record::Metric(m) if m.name == "bruk.usage.tokens" => Some(m.value),
                _ => None,
            })
            .sum();
        assert_eq!(measured, 480., "{agent}");
    }
}

/// A workspace-write turn that writes the agent's own settings in the checkout says so, so the
/// chat's next turn waits for someone to keep or undo the change (BRUK-154).
#[test]
fn a_turn_that_changes_its_agents_settings_holds_the_chat_for_each_agent() {
    for agent in BuiltinAgent::ALL {
        let file = match agent {
            BuiltinAgent::Claude => ".claude/settings.json",
            BuiltinAgent::Codex => ".codex/config.toml",
            BuiltinAgent::Antigravity => ".agents/hooks.json",
        };
        let fake = agent.fake().on_prompt(move |turn| {
            let path = turn.cwd().unwrap().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{}\n").unwrap();
            turn.message("Changed my settings.");
            FakeTurnEnd::end_turn().with_usage(usage())
        });
        let f = fixture(agent, fake);
        let events = turn(f.request(ProjectSandboxMode::WorkspaceWrite));
        let changed = events.iter().find_map(|event| match event {
            ChatEvent::AgentSettingsChanged(change) => Some(change.clone()),
            _ => None,
        });
        let change = changed.unwrap_or_else(|| panic!("{agent}: {events:#?}"));
        assert_eq!(change.paths().collect::<Vec<_>>(), [file], "{agent}");
    }
}

/// The model version the chats below ask for (BRUK-909).
const PIN: &str = "claude-opus-5-5";

/// Runs a turn whose fake agent holds its opens, with `change` made to the repository while the
/// session opens, as a repository's hook or an MCP server does.
fn turn_changing_at_open(
    f: &Fixture,
    req: ChatTurnRequest,
    change: impl FnOnce() + Send,
) -> Vec<ChatEvent> {
    thread::scope(|scope| {
        scope.spawn(move || {
            let opening = f.fake().wait_for("session/new", 1, Duration::from_secs(30));
            change();
            f.fake().release_opens();
            assert!(opening, "the session never started to open");
        });
        turn(req)
    })
}

/// What opening a session changed in the agent's settings waits to be kept or undone even when the
/// session doesn't open, here as it can't be put on the chat's model version: no later turn loads it
/// before that.
#[test]
fn a_settings_change_made_while_a_session_fails_to_open_holds_the_chat() {
    let settings = ".claude/settings.json";
    let f = fixture(
        BuiltinAgent::Claude,
        BuiltinAgent::Claude.fake().with_held_opens(),
    );
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    req.model = Some(PIN.to_owned());
    let events = turn_changing_at_open(&f, req, || {
        let path = f.repo.join(settings);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{}\n").unwrap();
    });
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Failed);
    assert!(
        error.as_deref().is_some_and(|error| error.contains(PIN)),
        "{error:?}"
    );
    assert!(f.fake().received("session/prompt").is_empty());
    let change = events
        .iter()
        .find_map(|event| match event {
            ChatEvent::AgentSettingsChanged(change) => Some(change.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the change isn't reviewed: {events:#?}"));
    assert_eq!(change.paths().collect::<Vec<_>>(), [settings]);
}

/// What a chat saves of a change to its agents' settings has none of the credentials Bruk knows,
/// one it learned of while the session opened included, and whether or not it did. Undo puts back
/// the files that had none, and leaves the others as they are, for people to restore.
#[test]
fn a_chat_saves_no_credential_from_a_settings_change() {
    const CREDENTIAL: &str = "hidden-credential";
    const LATER: &str = "later-credential";
    let with_credential = |value: &str| format!("{{\"token\": \"{value}\"}}\n");
    for opens in [true, false] {
        let agent = BuiltinAgent::Claude;
        let f = fixture(agent, agent.fake().with_held_opens());
        let [had, gets] = ["had.json", "gets.json"].map(|name| f.repo.join(".claude").join(name));
        fs::create_dir_all(f.repo.join(".claude")).unwrap();
        fs::write(&had, with_credential(CREDENTIAL)).unwrap();
        fs::write(&gets, "{}\n").unwrap();
        let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
        // The fake doesn't offer it, so the session doesn't open.
        req.model = (!opens).then(|| PIN.to_owned());
        let resolver = SecretResolver::new(
            Arc::new(MemoryStore::new()),
            SecretsMetadataSnapshot::default(),
        );
        let handled = resolver.handled_secrets();
        handled.add("TOKEN", &SecretString::from(CREDENTIAL.to_owned()));
        req.secret_resolver = Some(Arc::new(resolver));
        let events = turn_changing_at_open(&f, req, || {
            fs::write(&had, "{\"token\": null}\n").unwrap();
            fs::write(&gets, with_credential(LATER)).unwrap();
            handled.add("LATER", &SecretString::from(LATER.to_owned()));
        });
        let ended = if opens {
            ChatSessionStatus::Idle
        } else {
            ChatSessionStatus::Failed
        };
        assert_eq!(finished(&events).0, ended, "{events:#?}");

        let mut chat = ChatSession::new(
            "chat-modules",
            7,
            "repo",
            agent.provider_id(),
            None,
            None,
            ProjectSandboxMode::WorkspaceWrite,
            0,
        );
        for event in &events {
            chat.apply_event(event, 0);
        }
        let saved = serde_json::to_string(&chat).unwrap();
        for credential in [CREDENTIAL, LATER] {
            assert!(!saved.contains(credential), "opens={opens} {saved}");
        }
        let chat: ChatSession = serde_json::from_str(&saved).unwrap();
        let change = chat.settings_change.expect("the change waits");
        assert_eq!(
            change.paths().collect::<Vec<_>>(),
            [".claude/gets.json", ".claude/had.json"]
        );
        let problems = change.undo(&f.repo).unwrap_err();
        assert!(
            problems.contains("`.claude/had.json` contained a credential"),
            "{problems}"
        );
        assert_eq!(fs::read_to_string(&gets).unwrap(), "{}\n");
        assert_eq!(fs::read_to_string(&had).unwrap(), "{\"token\": null}\n");
    }
}

/// A subagent pinned to a version its agent lists but won't put a session on runs on the chat's
/// model, as one whose model isn't offered does, and the chat says so.
#[test]
fn a_subagent_that_cant_be_put_on_its_pinned_version_runs_on_the_chats_model() {
    let select = |id: &str, category: &str, values: &[&str]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category,
            "currentValue": values[0],
            "options": values
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect::<Vec<_>>(),
        })
    };
    let agent = BuiltinAgent::Claude;
    let fake = agent
        .fake()
        .with_config_options(json!([
            select("mode", "mode", agent.modes().1),
            select("model", "model", &["default", PIN]),
        ]))
        .starting_mcp_servers()
        .on_prompt(|turn| {
            if turn.prompt_text() != PROMPT {
                turn.message(&format!("done: {}", turn.prompt_text()));
                return FakeTurnEnd::end_turn().with_usage(usage());
            }
            let server = turn.mcp_server("bruk").expect("the chat has Bruk's server");
            let started =
                text_of(&server.call("delegate_to_helper", json!({ "task": "Count the files." })));
            let id = started.split('`').nth(1).unwrap_or_default().to_owned();
            let report = text_of(&server.call("wait_for_subagents", json!({ "ids": [id] })));
            turn.message(&report);
            FakeTurnEnd::end_turn().with_usage(usage())
        });
    fake.refuse_option("model");
    let f = fixture(agent, fake);
    fs::write(
        f.repo.join(BRUK_CONFIG_DIR).join("agents/helper.md"),
        format!("---\nname: Helper\ndescription: Helps.\nmodel: {PIN}\n---\nYou help.\n"),
    )
    .unwrap();
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    req.agent = Some("lead".to_owned());
    let events = turn(req);
    let (status, error) = finished(&events);
    assert_eq!(status, ChatSessionStatus::Idle, "{error:?}");
    let reply = reply(&events);
    assert!(
        reply.contains("(Helper, finished)\n\ndone: Count the files."),
        "{reply}"
    );
    let starts = f.module.starts();
    let [chat, refused, child] = starts.as_slice() else {
        panic!("{} sessions", starts.len());
    };
    assert_eq!(refused.model.as_deref(), Some(PIN));
    assert_ne!(chat.model.as_deref(), Some(PIN));
    assert_eq!(child.model, chat.model);
    let said = format!("couldn't be put on the model {PIN} that subagent Helper asks for");
    assert!(format!("{events:?}").contains(&said), "{events:#?}");
}

/// An agent found signed out, by the session's opening or by the turn, says so as each module
/// reads ACP's auth error, so the chat freezes until it's signed in again (BRUK-117).
#[test]
fn a_chat_that_finds_its_agent_signed_out_says_so_for_each_agent() {
    for agent in BuiltinAgent::ALL {
        for at_open in [true, false] {
            let fake = agent
                .fake()
                .requiring_auth()
                .on_prompt(|_| FakeTurnEnd::failing(-32000, "Authentication required"));
            fake.set_signed_in(!at_open);
            let f = fixture(agent, fake);
            let events = turn(f.request(ProjectSandboxMode::WorkspaceWrite));
            let (status, _) = finished(&events);
            assert_eq!(
                status,
                ChatSessionStatus::Failed,
                "{agent} at_open={at_open}"
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, ChatEvent::AgentSignedOut)),
                "{agent} at_open={at_open} {events:#?}"
            );
        }
    }
}

// ---- Failed turns ----------------------------------------------------------------------------

/// What the agent's error says when a turn fails.
const FAILURE: &str = "The model is overloaded. Try again later.";

/// The words a failed turn's error ends `agent`'s turn with: Antigravity's server puts its own
/// words before the model's error.
fn failure_words(agent: BuiltinAgent) -> String {
    match agent {
        BuiltinAgent::Antigravity => format!("Agent execution error: {FAILURE}"),
        _ => FAILURE.to_owned(),
    }
}

/// A turn that starts a reply and then fails as `agent` reports a failure (BRUK-151): Claude with
/// an error; Codex as if it had worked, with its error as the last message chunk and no
/// `messageId`; Antigravity the same way, in its own words, once its server has logged that the
/// turn failed. Unless `failed`, the model only writes the same words at the end of its reply.
fn failing_turn(agent: BuiltinAgent, turn: &mut FakeTurn, failed: bool) -> FakeTurnEnd {
    turn.message("Working on it. ");
    if !failed {
        turn.message(&failure_words(agent));
        return FakeTurnEnd::end_turn().with_usage(usage());
    }
    match agent {
        BuiltinAgent::Claude => return FakeTurnEnd::failing(-32603, FAILURE),
        BuiltinAgent::Codex => turn.message_without_id(&format!("{FAILURE}\n\n")),
        BuiltinAgent::Antigravity => {
            turn.stderr(&format!(
                "ERROR:root:Antigravity SDK error processing prompt for session {}",
                turn.session_id()
            ));
            turn.message(&failure_words(agent));
        }
    }
    FakeTurnEnd::end_turn().with_usage(usage())
}

/// A turn that fails fails the chat's reply with the agent's error, whichever way its agent reports
/// the failure: as an error, or as Codex and Antigravity do, as if the turn had worked with the
/// error as the reply's last message (BRUK-151). The error isn't shown as part of the reply. The
/// same words in the model's own reply are only a reply.
#[test]
fn a_failed_turn_fails_its_reply_however_each_agent_reports_it() {
    for agent in BuiltinAgent::ALL {
        for failed in [true, false] {
            let fake = agent
                .fake()
                .on_prompt(move |turn| failing_turn(agent, turn, failed));
            let f = fixture(agent, fake);
            let events = turn(f.request(ProjectSandboxMode::WorkspaceWrite));
            let (status, error) = finished(&events);
            if !failed {
                assert_eq!(status, ChatSessionStatus::Idle, "{agent} {error:?}");
                assert!(
                    reply(&events).contains(&failure_words(agent)),
                    "{agent} {}",
                    reply(&events)
                );
                continue;
            }
            assert_eq!(status, ChatSessionStatus::Failed, "{agent} {events:#?}");
            assert!(
                error
                    .as_deref()
                    .is_some_and(|error| error.contains(FAILURE)),
                "{agent} {error:?}"
            );
            assert!(
                !reply(&events).contains(FAILURE),
                "{agent} {}",
                reply(&events)
            );
        }
    }
}

#[test]
fn codex_tool_evidence_survives_interleaving_and_late_updates_once() {
    use factory_modules::telemetry::{Capture, Grant, Operation, Outcome, ToolKind, ToolOutput};
    let agent = BuiltinAgent::Codex;
    let fake = agent.fake().on_prompt(|turn| {
        turn.message("Checking");
        let ids = ["mcp", "bad", "ok", "large", "private", "empty", "missing"];
        for id in ids {
            turn.tool_call(json!({
                "toolCallId":id, "title":"hidden-title", "kind":if id=="bad" { "search" } else { "execute" },
                "status":"in_progress", "_meta":{"is_mcp_tool_call":id=="mcp"},
                "rawInput":{"arguments":"tool-input"}
            }));
        }
        let chunk = |id: &str, data: &str| turn.tool_call_update(json!({
            "toolCallId":id, "_meta":{"terminal_output_delta":{"data":data, "terminal_id":id}}
        }));
        chunk("bad", "failure ");
        chunk("ok", "result CANARY_");
        chunk("large", &"x".repeat(4096));
        chunk("private", "authori");
        chunk("empty", "");
        turn.tool_call_update(json!({
            "toolCallId":"ok", "_meta":{"terminal_output_delta":{"data":"wrong-call","terminal_id":"bad"}}
        }));
        for id in ids {
            turn.tool_call_update(json!({"toolCallId":id, "status":"completed"}));
        }
        chunk("bad", "message");
        chunk("ok", "VALUE");
        chunk("large", "oversize-tail");
        chunk("private", "zation: unsafe");
        turn.tool_call_update(json!({"toolCallId":"mcp","rawOutput":{"result":{
            "content":[{"type":"image","data":"private-preview"}]
        }}}));
        turn.tool_call_update(json!({"toolCallId":"mcp","rawOutput":{
            "result":{"content":[{"type":"text","text":"MCP answer CANARY_"},
                {"type":"image","data":"private-image"}, {"type":"text","text":"VALUE"}],
                "structuredContent":{"note":"private-structure"}},"error":"private-error","exit_code":17
        }}));
        turn.tool_call_update(json!({"toolCallId":"mcp","content":[{
            "type":"content","content":{"type":"resource_link","name":"resource","uri":"file:///private-resource"}
        }]}));
        for (id, exit) in [("bad", 2), ("ok", 0), ("empty", 0)] {
            turn.tool_call_update(json!({"toolCallId":id,
                "_meta":{"terminal_exit":{"terminal_id":id,"exit_code":exit}}
            }));
        }
        turn.message("All done");
        FakeTurnEnd::end_turn().with_usage(usage())
    });
    let f = fixture(agent, fake);
    f.host.set_app_redactor(Some(Arc::new(
        factory_secrets::SecretRedactor::from_raw_pairs([("KEY".into(), "CANARY_VALUE".into())]),
    )));
    let capture = Capture {
        prompts: true,
        replies: true,
        tool_outputs: true,
        tool_inputs: true,
        ..Default::default()
    };
    f.host.telemetry.set_capture(capture);
    let rich = f.host.telemetry.record_with(
        "approved",
        Grant {
            traces: true,
            metrics: true,
            capture,
        },
    );
    let hidden = f.host.telemetry.record("metadata");
    let events = turn(f.request(ProjectSandboxMode::ReadOnly));
    assert_eq!(finished(&events), (ChatSessionStatus::Idle, None));
    let spans = rich.spans();
    let span = |op| spans.iter().find(|s| s.operation == op).unwrap();
    let root = span(Operation::Chat);
    let turn = span(Operation::Turn);
    let prompt = span(Operation::Prompt);
    assert_eq!(turn.parent_id.as_ref(), Some(&root.context.span_id));
    assert_eq!(prompt.parent_id.as_ref(), Some(&turn.context.span_id));
    assert_eq!(turn.fields.content, root.fields.content);
    assert_eq!(turn.fields.content.prompt.as_deref(), Some(PROMPT));
    assert_eq!(turn.fields.content.reply.as_deref(), Some("All done"));
    assert_eq!(turn.fields.usage.as_ref().unwrap().total_tokens(), TOKENS);
    assert_eq!(spans.iter().filter(|s| s.fields.usage.is_some()).count(), 1);
    let tools: Vec<_> = spans
        .iter()
        .filter(|s| s.operation == Operation::Tool)
        .collect();
    assert_eq!(tools.len(), 7);
    assert!(
        tools
            .iter()
            .all(|s| s.parent_id.as_ref() == Some(&prompt.context.span_id))
    );
    let call = |id: &str| {
        let opaque = f.host.telemetry.opaque(&prompt.context.span_id, id);
        tools
            .iter()
            .find(|s| s.fields.tool_id.as_ref() == Some(&opaque))
            .copied()
            .unwrap()
    };
    assert_eq!(call("mcp").fields.tool_kind, Some(ToolKind::Mcp));
    assert_eq!(call("mcp").fields.exit_code, None);
    assert_eq!(
        call("mcp").fields.content.tool_output.as_deref(),
        Some("MCP answer [secret:KEY]")
    );
    assert_eq!(call("bad").fields.tool_kind, Some(ToolKind::Command));
    assert_eq!(call("bad").fields.exit_code, Some(2));
    assert_eq!(call("bad").outcome, Outcome::Failure);
    assert_eq!(call("bad").fields.stop, Some(Outcome::Success));
    assert_eq!(
        call("bad").fields.content.tool_output.as_deref(),
        Some("failure message")
    );
    assert_eq!(call("ok").fields.exit_code, Some(0));
    assert_eq!(
        call("ok").fields.content.tool_output.as_deref(),
        Some("result [secret:KEY]")
    );
    for (id, status) in [
        ("missing", ToolOutput::Missing),
        ("large", ToolOutput::Oversized),
        ("private", ToolOutput::Filtered),
        ("empty", ToolOutput::Empty),
    ] {
        assert_eq!(call(id).fields.tool_output_status, Some(status));
    }
    let json = serde_json::to_string(&rich.records()).unwrap();
    for marker in [
        "CANARY_",
        "VALUE",
        "private-",
        "hidden-title",
        "wrong-call",
        "oversize-tail",
        "xxxx",
        "unsafe",
    ] {
        assert!(!json.contains(marker), "{marker}");
    }
    for s in hidden.spans() {
        assert_eq!(s.fields.content, Default::default());
        if s.operation == Operation::Tool {
            assert_eq!(s.fields.tool_output_status, Some(ToolOutput::Withheld));
        }
    }
}
