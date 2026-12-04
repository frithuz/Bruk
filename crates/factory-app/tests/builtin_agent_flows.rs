//! Headless Native Shell UI flows with Bruk's own agent modules (BRUK-74): the app loads the
//! module crates of Claude, Codex and Antigravity themselves in place of its built-in modules
//! (`factory_store::replace_builtin_modules`), each with the fake ACP agent standing in for the
//! agent it installs (`factory_modules::testing`), and chats through them.
//!
//! The module host is the process's, so the tests here run one at a time, each holding `SERIAL`.

mod common;

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use factory_modules::testing::{BuiltinAgent, FakeTurnEnd, ModuleUnderTest};
use factory_storage::ProjectDatabase;
use factory_types::AgentProviderId;
use nsh_testing::Headless;
use serde_json::json;
use tempfile::TempDir;

#[allow(unused_imports)]
use common::*;

const WAIT: Duration = Duration::from_secs(10);

/// One test at a time: the module host and the modules it loads are the process's.
static SERIAL: Mutex<()> = Mutex::new(());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Adds `agent` to what the app at `db_path` has saved, as if the user had added it in
/// Settings › Providers: a new Bruk folder lists no agents.
fn add_agent(db_path: &Path, agent: &AgentProviderId) {
    let db = ProjectDatabase::open(db_path).unwrap();
    let mut prefs = db
        .load_preferences()
        .unwrap()
        .unwrap_or_else(factory_core::AppPreferences::empty);
    prefs.add_agent_account(agent);
    db.save_preferences(&prefs).unwrap();
}

/// Links the folder at `repo_dir` as the project `name`, and opens its chats.
fn open_chats_for(app: &mut Headless, name: &str, repo_dir: &Path) {
    app.press("id:dashboard-empty-register-project").unwrap();
    app.wait_for("Add a project").unwrap();
    app.press("id:register-mode-link").unwrap();
    app.type_text("text:Project name", name).unwrap();
    app.type_text("text:Repository path", &repo_dir.display().to_string())
        .unwrap();
    app.press("role:button[Link Project]").unwrap();
    app.wait_for(&format!("Registered project '{name}'"))
        .unwrap();
    app.press("id:sidebar-chats-1").unwrap();
    app.wait_for(&format!("Chat with an agent in {name}"))
        .unwrap();
}

/// A chat with each of Bruk's own agents runs through that agent's module crate: the message
/// reaches the agent the module starts, and its reply, the tokens it used and the cost Claude
/// reports show in the chat.
#[test]
fn each_agent_answers_a_chat_through_its_own_module() {
    let _serial = lock(&SERIAL);
    for agent in BuiltinAgent::ALL {
        let module = ModuleUnderTest::new(
            agent,
            agent.fake().on_prompt(move |turn| {
                // Claude reports what its turns cost; the others don't.
                if agent == BuiltinAgent::Claude {
                    turn.add_cost(0.02, 1_000, 200_000);
                }
                turn.message(&format!("{agent} read the README."));
                FakeTurnEnd::end_turn().with_usage(
                    json!({ "inputTokens": 1000, "outputTokens": 50, "totalTokens": 1050 }),
                )
            }),
        );
        factory_store::replace_builtin_modules(vec![module.module()]);
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo_dir = temp.path().join("modules-repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        add_agent(&db_path, &agent.provider_id());

        let mut app = start_with_db(db_path);
        open_chats_for(&mut app, "modules-repo", &repo_dir);
        app.type_text("id:chat-composer-input", "Explain the README")
            .unwrap();
        app.press("id:chat-send-btn").unwrap();
        app.wait_for_within(&format!("{agent} read the README."), WAIT)
            .unwrap_or_else(|err| panic!("{agent}: {err}: {:?}", app.screen().texts()));
        // Claude's own figure, at API rates on a login that isn't an API key: marked with a tilde.
        let cost = match agent {
            BuiltinAgent::Claude => "~$0.02",
            BuiltinAgent::Codex | BuiltinAgent::Antigravity => "no cost reported",
        };
        app.wait_for(&format!("{agent} · 1 message · 1K tokens · {cost}"))
            .unwrap_or_else(|err| panic!("{agent}: {err}: {:?}", app.screen().texts()));
        let prompts = module.fake().received("session/prompt");
        assert_eq!(prompts.len(), 1, "{agent}");
        assert!(
            prompts[0]["prompt"]
                .to_string()
                .contains("Explain the README"),
            "{agent}: {}",
            prompts[0]
        );
        drop(app);
    }
}
