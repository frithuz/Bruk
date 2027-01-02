//! Exercise the checkout's workflow, including the frozen composite, in
//! a profile with no IP access. Each launch is a fresh process so the
//! interrupted run has no chance to flush after the simulated crash.
use super::*;
use factory_runner::LocalRunner;
use factory_store::{self as store, run_page as nav};
use factory_workflows::{RunExecutionState as State, WorkflowRunViewData as View};
use nsh_core::{
    element::{Root, on_host_event},
    prelude::effect,
};
use std::{
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

mod activity;
mod barrier;
mod checkout;
mod evidence;
mod provider;
mod views;

const PHASE: &str = "BRUK_OFFLINE_FEATURE_PHASE";
const RUN: &str = "implement-feature";
const PROJECT: &str = "local";
const NOTE: &str = "Include migration instructions.";
const LIMIT: Duration = Duration::from_secs(60);
const CLOCK: &str = "BRUK_OFFLINE_FEATURE_CLOCK";

fn now() -> i64 {
    std::env::var(CLOCK).unwrap().parse().unwrap()
}

#[test]
fn confirmed_pause_preserves_the_project_review() {
    exercise(false)
}
#[test]
fn interruption_preserves_the_project_review() {
    exercise(true)
}

fn exercise(crash: bool) {
    if let Ok(phase) = std::env::var(PHASE) {
        let root = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(std::env::current_dir().unwrap(), root);
        assert_eq!(
            fs::read_to_string(root.join("fixture")).unwrap(),
            now().to_string()
        );
        child(&root, crash, phase == "restart");
        return;
    }
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let clock = (factory_types::current_unix_millis() + 300_000).to_string();
    fs::write(root.join("fixture"), &clock).unwrap();
    let exe = std::env::current_exe().unwrap();
    let thread = std::thread::current();
    let test = thread.name().unwrap();
    for phase in ["first", "restart"] {
        let result = Command::new("/usr/bin/sandbox-exec")
            .args(["-p", factory_types::self_host::OFFLINE])
            .arg(&exe)
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .current_dir(&root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("LANG", "en_US.UTF-8")
            .env(CLOCK, &clock)
            .env(PHASE, phase)
            .output()
            .unwrap();
        let code = if phase == "first" && crash { 71 } else { 0 };
        assert_eq!(
            result.status.code(),
            Some(code),
            "{phase}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(root.join(phase).is_file(), "missing receipt from {phase}");
        assert!(!root.join("unexpected").exists());
    }
    assert_eq!(fs::read_to_string(root.join("setup")).unwrap(), "install\n");
    assert_eq!(
        fs::read_to_string(root.join("verification")).unwrap(),
        "verify\n".repeat(4)
    );
    assert_eq!(git(&root.join("project"), &["status", "--porcelain"]), "");
    assert_eq!(
        git(
            &root.join("origin"),
            &["branch", "--format=%(refname:short)"]
        ),
        "main"
    );
    let script = fs::read_to_string(root.join("turns")).unwrap();
    let mut calls = script.lines().collect::<Vec<_>>();
    let mut expected = vec![
        "challenge",
        "answers",
        "refine",
        "challenge",
        "red",
        "green",
        "helper",
        "repair",
        "refactor",
        "assess",
        "fix",
        "assess",
        "prepare request",
    ];
    for _ in 0..2 {
        expected.extend(provider::REVIEWERS);
    }
    calls.sort();
    expected.sort();
    assert_eq!(calls, expected);
}

struct Desktop {
    app: App,
    active: Arc<Mutex<Option<View>>>,
    path: PathBuf,
    pending: Vec<View>,
    barrier: barrier::BeforePublish,
}

impl Desktop {
    fn open(root: &Path, restore: Option<String>) -> Self {
        let path = root.join("factory.db");
        let db = path.clone();
        let barrier = barrier::BeforePublish::default();
        let runner = barrier.clone();
        let active = Arc::new(Mutex::new(None));
        let state = active.clone();
        let mut app = start_window(Root::new::<crate::run_page::RunWindow>(|| ()), move || {
            nav::set_clock(Some(now()));
            store::init_with_database_path_and_path_lookup(
                &db,
                store::PathLookup::ExplicitPath("/usr/bin:/bin".into()),
                runner.clone(),
            );
            let read = state.clone();
            effect(move || {
                let out = read.clone();
                on_host_event("snapshot", move |_| {
                    *out.lock().unwrap() = Some(nav::Active.with_untracked(Clone::clone))
                });
                on_host_event("start", |_| {
                    store::open_workflows_for_project(1);
                    store::open_workflows_run_form(RUN);
                    store::toggle_run_form_issue("issue", &checkout::issue());
                    assert!(
                        store::start_run_from_form(RUN),
                        "{:?}",
                        store::status_message()
                    );
                });
                on_host_event("open", |id| {
                    store::open_workflow_run_by_id(id.as_str().unwrap())
                });
            });
        });
        wait_until(&mut app, "checking the offline provider", || {
            saved_check(&path) == Some(ready_as("me@example.com"))
        });
        if let Some(id) = restore {
            app.send_host_event("open", id.into()).unwrap();
        } else {
            app.send_host_event("start", true.into()).unwrap();
        }
        Self {
            app,
            active,
            path,
            pending: Vec::new(),
            barrier,
        }
    }

    fn view(&mut self) -> View {
        self.app.send_host_event("snapshot", true.into()).unwrap();
        lock(&self.active).take().unwrap()
    }

    fn check(&mut self, phase: &str) {
        let view = self.view();
        eprintln!(
            "{phase} {:?} {} tries {}",
            view.execution_state,
            view.workflow_name,
            view.facts.tries.len()
        );
        assert_eq!(view.workflow_name, "Implement Feature");
        assert!(view.chart.is_some());
        self.evidence(phase, &view);
    }
}

fn child(root: &Path, crash: bool, restart: bool) {
    look_for_relay_flag();
    let fake = Fake::ready();
    let _modules = with_fake(&fake);
    provider::install(&fake, root);
    if !restart {
        checkout::create(root);
    }
    let db = ProjectDatabase::open(root.join("factory.db")).unwrap();
    let restore = restart.then(|| db.list_all_workflow_runs().unwrap().pop().unwrap().id);
    let mut desktop = Desktop::open(root, restore);
    if restart {
        desktop.check("restart");
        crate::run_page::selected(&desktop.app, "story");
        if crash {
            desktop
                .app
                .wait_for_within("id:wf-recovery-check", RUN_WAIT)
                .unwrap();
            desktop.app.press("id:wf-recovery-check").unwrap();
            desktop
                .app
                .wait_for_within("id:wf-recovery-continue", RUN_WAIT)
                .unwrap();
            desktop.app.press("id:wf-recovery-continue").unwrap();
        } else {
            desktop.app.press("id:wf-header-pause").unwrap();
        }
        desktop
            .app
            .wait_for_within("id:rp-review-note", RUN_WAIT)
            .unwrap();
        desktop.check("resumed");
        assert_eq!(
            desktop
                .app
                .screen()
                .input_text("id:rp-review-note")
                .unwrap(),
            Some(NOTE)
        );
        desktop.app.press("id:wf-approve-gate-btn").unwrap();
        wait_for_run_saved(&mut desktop.app, 1, State::Stopped);
        desktop.check("stopped");
        assert!(desktop.barrier.arrived.load(Ordering::SeqCst));
        assert!(!desktop.barrier.dispatched.load(Ordering::SeqCst));
        assert!(fake.prompt_texts().is_empty());
        fs::write(root.join("restart"), "stopped").unwrap();
        return;
    }
    desktop
        .app
        .wait_for_within("id:wf-run-answer-1", RUN_WAIT)
        .unwrap();
    desktop.check("questions");
    desktop.app.press("id:wf-run-suggestion-0-0").unwrap();
    desktop
        .app
        .type_text("id:wf-run-answer-1", "Keep tabs")
        .unwrap();
    desktop.app.press("id:wf-run-send-answers").unwrap();
    for step in ["repair", "fix"] {
        wait_until(&mut desktop.app, step, || fake.state().turn_held);
        let title = if step == "repair" {
            "Implement the feature and verify focused tests"
        } else {
            "Compare findings with prior attempts and fix what remains"
        };
        desktop
            .app
            .wait_for(&format!("id:rp-explanation >> text:{title}"))
            .unwrap();
        desktop.check(step);
        fake.state().release_turn = true;
        wait_until(&mut desktop.app, "next turn", || !fake.state().turn_held);
    }
    desktop
        .app
        .wait_for_within("id:rp-review-note", RUN_WAIT)
        .unwrap();
    desktop.check("gate");
    desktop.app.type_text("id:rp-review-note", NOTE).unwrap();
    wait_until(&mut desktop.app, "saving the review draft", || {
        db.review_drafts()
            .unwrap()
            .iter()
            .any(|(_, d)| d.general == NOTE)
    });
    desktop.app.press_key("mod+3").unwrap();
    crate::run_page::selected(&desktop.app, "timeline");
    if !crash {
        desktop.app.press("id:wf-header-pause").unwrap();
        wait_for_run_saved(&mut desktop.app, 1, State::Paused);
        desktop.check("paused");
    }
    fs::write(root.join("first"), "waiting").unwrap();
    if crash {
        std::process::exit(71);
    }
}
