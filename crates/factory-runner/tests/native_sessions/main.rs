//! Run the same agent adapter and scripted ACP peer behind both session paths.
//! The child process communicates exclusively over the SDK protocol.

mod chat;
mod workflow;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use factory_config::SandboxNetworkPolicy;
use factory_module_api::{
    Module, ModuleContext, ModuleError, ModuleId, ModuleManifest, agent::AgentProvider,
};
use factory_modules::{
    AgentModules, FakeClock, McpRelay, ModuleHost, ModuleHostConfig, ModuleHostSlot,
    SubagentSettings,
    packages::EXTERNAL_DIR,
    testing::{BuiltinAgent, FakeTurn, FakeTurnEnd, ModuleUnderTest},
};
use factory_types::ProjectSandboxMode;
use factory_workflows::definitions::{BRUK_CONFIG_DIR, BrukCatalog};
use serde_json::json;

const AGENT: BuiltinAgent = BuiltinAgent::Claude;
const PEER: &str = "local-acp";
const WAIT: Duration = Duration::from_secs(15);

fn main() {
    if env::current_exe().unwrap().file_stem().unwrap() == PEER {
        return factory_module_sdk::run(module()).unwrap();
    }
    type Case = (&'static str, fn(&Fixture));
    let cases: &[Case] = &[
        ("chat_session", chat::exercise),
        ("workflow_session", workflow::exercise),
    ];
    // Nextest asks for ignored cases separately. Neither of these is ignored.
    if env::args().any(|arg| arg == "--ignored") {
        return;
    }
    if env::args().any(|arg| arg == "--list") {
        for (name, _) in cases {
            println!("{name}: test");
        }
        return;
    }
    let filter = env::args().skip(1).find(|arg| !arg.starts_with('-'));
    for (name, run) in cases {
        if filter.as_ref().is_none_or(|filter| name.contains(filter)) {
            for remote in [false, true] {
                eprintln!("{name} (native = {remote})");
                let f = fixture(remote);
                run(&f);
                f.host.shutdown();
            }
        }
    }
}

// Built-in IDs are reserved. Give the test package its own identity and
// keep the actual agent adapter, fake installation and session handling.
struct Local(ModuleUnderTest);
impl Module for Local {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = self.0.manifest();
        manifest.id = ModuleId::from_static("acme.acp");
        manifest
    }
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.0.init(ctx)
    }
    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        self.0.agent_providers()
    }
}

fn module() -> Local {
    Local(ModuleUnderTest::new(
        AGENT,
        AGENT.fake().starting_mcp_servers().on_prompt(script),
    ))
}

fn script(turn: &mut FakeTurn) -> FakeTurnEnd {
    let usage = json!({"inputTokens":1000,"outputTokens":50,"totalTokens":1050});
    match turn.prompt_text().as_str() {
        "delegate" => {
            let server = turn.mcp_server("bruk").expect("Bruk MCP relay");
            let start = server.call("delegate_to_helper", json!({"task":"Count files."}));
            let id = start["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .split('`')
                .nth(1)
                .unwrap();
            let result = server.call("wait_for_subagents", json!({"ids":[id]}));
            turn.message(result["result"]["content"][0]["text"].as_str().unwrap());
        }
        "Count files." => turn.message("Helper found three."),
        "check policy" => {
            let path = turn.cwd().unwrap().join("README.md");
            let option = turn.request_permission(
                json!({
                    "toolCallId":"edit", "title":"Edit README.md", "kind":"edit",
                    "locations":[{"path":path}],
                    "rawInput":{"file_path":path,"old_string":"a","new_string":"b"},
                    "_meta":{"claudeCode":{"toolName":"Edit"}}
                }),
                json!([
                    {"optionId":"allow","name":"Allow","kind":"allow_once"},
                    {"optionId":"reject","name":"Reject","kind":"reject_once"}
                ]),
            );
            turn.message(&format!("decision {:?}", option));
        }
        "resume" => turn.message(&format!("resumed {}", turn.session_id())),
        "hold" => {
            turn.message("Waiting.");
            turn.tool_call(json!({"toolCallId":"read","title":"Read README.md","kind":"read","status":"completed"}));
            if turn.wait_for_cancel(WAIT) {
                return FakeTurnEnd::cancelled().with_usage(usage);
            }
            turn.message("Never stopped.");
        }
        _ => {
            if turn
                .prompt()
                .iter()
                .any(|p| p["type"] == "image" && p["mimeType"] == "image/png")
            {
                turn.message("Saw the image. ");
            }
            turn.message("Working. ");
            let note = turn.wait_for_steering(WAIT).unwrap_or_default();
            turn.message(&format!("Got {note}"));
        }
    }
    FakeTurnEnd::end_turn().with_usage(usage)
}

struct Fixture {
    host: Arc<ModuleHost>,
    repo: PathBuf,
    clock: FakeClock,
    _home: tempfile::TempDir,
}

impl Fixture {
    fn modules(&self) -> AgentModules {
        AgentModules::new(
            ModuleHostSlot::running(self.host.clone()),
            [AGENT.provider_id()],
        )
    }
}

fn fixture(remote: bool) -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let repo = home.path().join("repo");
    let agents = repo.join(BRUK_CONFIG_DIR).join("agents");
    fs::create_dir_all(&agents).unwrap();
    for (name, extra) in [
        ("worker", ""),
        ("careful", "tools:\n  deny: [Edit]\n"),
        ("lead", "subagents: [helper]\n"),
        ("helper", "sandbox: read_only\n"),
    ] {
        fs::write(
            agents.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: Help.\n{extra}---\nYou help.\n"),
        )
        .unwrap();
    }
    fs::write(repo.join("README.md"), "a\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "init",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let root = home.path().join("modules");
    let clock = FakeClock::new();
    let config = ModuleHostConfig::new(&root)
        .with_mcp_relay(McpRelay::new(
            env!("CARGO_BIN_EXE_runner-mcp-relay"),
            Vec::<String>::new(),
        ))
        .with_clock(clock.clone());
    let module = Arc::new(module());
    let host = Arc::new(ModuleHost::start(
        config,
        if remote { vec![] } else { vec![module.clone()] },
    ));
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    if remote {
        install(&host, &root, &module);
    }
    Fixture {
        host,
        repo,
        clock,
        _home: home,
    }
}

fn install(host: &Arc<ModuleHost>, root: &Path, module: &Local) {
    let manifest = module.manifest();
    let dir = root.join(EXTERNAL_DIR).join(manifest.id.as_str());
    fs::create_dir_all(&dir).unwrap();
    let bin = env::current_exe().unwrap();
    let target = dir.join(PEER);
    // Concurrently linking and unlinking the running test executable on
    // macOS can kill a peer at launch, before it speaks the protocol.
    if cfg!(target_os = "macos") || fs::hard_link(&bin, &target).is_err() {
        fs::copy(bin, target).unwrap();
    }
    fs::write(
        dir.join("module.json"),
        json!({
            "entrypoint":PEER,"protocol":{"major":1,"minor":0},"manifest":manifest
        })
        .to_string(),
    )
    .unwrap();
    host.approve_package(&host.review_package(&manifest.id).unwrap())
        .unwrap();
    let (send, changed) = mpsc::channel();
    host.rescan_native(move || {
        let _ = send.send(());
    });
    changed.recv_timeout(WAIT).unwrap();
    changed.recv_timeout(WAIT).unwrap();
    assert!(
        host.native_packages()[0].running,
        "{:?}",
        host.native_packages()
    );
}
