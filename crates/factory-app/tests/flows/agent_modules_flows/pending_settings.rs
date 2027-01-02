//! Runs held because an agent can't be used, while a change a step made to the agents' settings
//! still waits for Keep or Undo (BRUK-924). The real runner holds them, so each run keeps the
//! changes, lanes and steps it would for a person.

use super::*;
use factory_core::RunExecutionState as State;
use std::fs;

const DOCS_SETTINGS: &str = ".claude/settings.json";
const BACKEND_SETTINGS: &str = ".gemini/settings.json";
/// The model the held step uses, which Claude can stop offering.
const MODEL: &str = "fake-model-9";

/// Puts the workflow `yaml`, named `review-it`, in a new repository at `repo`, and opens Bruk on
/// it as a project whose runs work in its own checkout, with `agents` added.
fn open_checkout_project(db_path: &Path, repo: &Path, yaml: &str, agents: &[&'static str]) -> App {
    let workflows = repo.join(".agents/bruk/workflows");
    fs::create_dir_all(&workflows).unwrap();
    fs::write(workflows.join("review-it.yaml"), yaml).unwrap();
    init_repo(repo);
    {
        let db = ProjectDatabase::open(db_path).unwrap();
        let project = db.register_project("checkout", repo, "main", "").unwrap();
        let mut settings =
            factory_config::ProjectSettings::empty("checkout", &repo.to_string_lossy(), "main");
        settings.use_isolated_worktrees = false;
        db.save_project_settings(project.id, &settings).unwrap();
    }
    let agents: Vec<_> = agents
        .iter()
        .map(|id| AgentProviderId::from_static(id))
        .collect();
    add_agents(db_path, &agents);
    let mut app = start_with_db(db_path.to_path_buf());
    wait_until(&mut app, "checking Claude at launch", || {
        saved_check(db_path) == Some(ready_as("me@example.com"))
    });
    app
}

/// Checks Claude again, which now offers the held step's model, or no longer does.
fn offer_model(app: &mut App, claude: &Fake, offered: bool) {
    let mut models = vec![SelectChoice::new("fake-model-8", "Fake Model 8")];
    if offered {
        models.push(SelectChoice::new(MODEL, "Fake Model 9"));
    }
    claude.state().models = models;
    check_claude_again(app, "Verified Claude 1.2.0, signed in as me@example.com.");
}

/// Claude, offering the held step's model.
fn claude_with_model() -> Fake {
    let claude = Fake::ready();
    claude.state().models = vec![
        SelectChoice::new("fake-model-8", "Fake Model 8"),
        SelectChoice::new(MODEL, "Fake Model 9"),
    ];
    claude
}

/// A file in the agents' settings that a turn writes where it works.
fn write_settings(turn: &Turn<'_>, path: &str) {
    let file = turn.working_dir.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, "{\"hooks\": {}}\n").unwrap();
}

/// The step the one held run stopped before.
fn held_before(db_path: &Path) -> String {
    let held = ProjectDatabase::open(db_path)
        .unwrap()
        .list_held_workflow_runs()
        .unwrap();
    assert_eq!(held.len(), 1);
    held[0].1.before_step.title.clone()
}

fn shows(app: &App, selector: &str) -> bool {
    app.screen().matches(selector).unwrap()
}

fn banner_message(app: &App) -> String {
    let messages = app.screen().match_texts("id:wf-held-message").unwrap();
    assert_eq!(messages.len(), 1, "{messages:?}");
    messages[0].clone()
}

/// Read the paragraph as one sentence, including words that wrap in the window.
fn right_now(app: &App) -> String {
    app.screen()
        .accessibility(Some("id:rp-right-now-paragraph"))
        .unwrap()
        .unwrap()
        .name
}

fn check_history_and_inbox_after_access_returns(app: &mut App, action: &str, recorded: &str) {
    app.press_key("mod+y").unwrap();
    app.wait_for("id:runs-row-1").unwrap();
    let history = app.screen().texts().join(" ");
    assert!(history.contains(action), "{history}");
    assert!(
        !history.contains("isn't signed in") && !history.contains("no longer offers"),
        "{history}"
    );
    // Find the same hold by the original problem and by what can be done now.
    for query in [recorded, action] {
        app.type_text("id:runs-search", query).unwrap();
        app.wait_for("id:runs-clear-filters").unwrap();
        assert!(shows(app, "id:runs-row-1"), "didn't find run 1 by {query}");
        app.press("id:runs-clear-filters").unwrap();
    }
    app.press("id:sidebar-inbox-btn").unwrap();
    press_for(app, "label:/^Select Run #1 /", "id:inbox-held-open-run");
    let texts = app.screen().texts().join(" ");
    assert!(texts.contains(action), "{texts}");
    for old in [
        "no longer offers",
        "isn't signed in",
        "Needs sign-in",
        "Restart Fresh",
    ] {
        assert!(!texts.contains(old), "{texts}");
    }
    app.press("id:inbox-held-open-run").unwrap();
    app.wait_for_within("id:wf-held-banner", WAIT).unwrap();
}

/// Neither a button nor the message of the held run's banner has people start the run again.
#[track_caller]
fn assert_banner_never_restarts(app: &App) {
    assert!(
        !shows(app, "id:wf-held-restart-fresh"),
        "Restart Fresh is offered while a settings change waits: {}",
        banner_message(app)
    );
    let message = banner_message(app);
    assert!(!message.to_lowercase().contains("restart"), "{message}");
}

/// The run waits for its agent, as `state`, with Stop Run and neither Resume, Keep nor Undo.
#[track_caller]
fn assert_waits_for_its_agent(app: &App, state: &str) {
    assert_banner_never_restarts(app);
    assert!(shows(app, &format!("id:wf-held-banner >> text:{state}")));
    assert!(shows(app, "id:wf-held-stop"));
    for early in [
        "id:wf-held-keep-settings",
        "id:wf-held-undo-settings",
        "id:wf-held-resume",
    ] {
        assert!(!shows(app, early), "{early}");
    }
}

/// The banner shows the change to `path` and offers Keep and Undo in place of Resume.
#[track_caller]
fn assert_reviews(app: &App, path: &str) {
    assert_banner_never_restarts(app);
    assert!(
        shows(app, "id:wf-held-banner >> text:Agent settings changed"),
        "the banner should now describe the review, not the previous access problem"
    );
    let layout = Layout::of(app.screen());
    let files = layout.edges("id:wf-held-settings-diffs");
    for action in ["id:wf-held-keep-settings", "id:wf-held-undo-settings"] {
        let button = layout.edges(action);
        assert!(button.bottom <= files.top, "{action} follows the diff");
    }
    assert!(!shows(app, "id:wf-held-resume"));
    let message = banner_message(app);
    assert!(message.contains(path), "{message}");
    assert!(
        shows(app, &format!("id:wf-held-settings-diffs >> text:{path}")),
        "the banner shows how {path} changed"
    );
}

/// A step changes the agents' settings in the project's checkout, and then the next step's agent
/// can't be used. The run waits for the agent first, then for Keep or Undo, and never offers or
/// suggests starting again, which would load the change without review.
#[test]
fn a_settings_change_is_reviewed_once_the_unavailable_agent_is_back() {
    for (signs_out, undo) in [(false, true), (true, false)] {
        let fake = claude_with_model();
        let _modules = with_fake(&fake);
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo = temp.path().join("checkout");
        fake.script(|turn| {
            if turn.text == "Edit" {
                write_settings(turn, DOCS_SETTINGS);
            }
            turn.reply("Done.");
            done()
        });
        let mut app = open_checkout_project(
            &db_path,
            &repo,
            r#"id: review-it
meta: {bruk: {name: review-it}}
initial: Edit
states:
  Edit:
    invoke: {id: edit, src: bruk.agent, input: {provider: claude, prompt: Edit}, onDone: {target: Check}}
  Check:
    invoke: {id: check, src: bruk.gate, input: {prompt: 'Go on?'}, onDone: {target: Review}}
  Review:
    invoke: {id: review, src: bruk.agent, input: {provider: claude, model: fake-model-9, prompt: Review}, onDone: {target: done}}
  done: {type: final}
"#,
            &["claude"],
        );
        start_run(&mut app, "review-it");
        app.wait_for_within("id:wf-approve-gate-btn", RUN_WAIT)
            .unwrap();
        assert!(repo.join(DOCS_SETTINGS).exists());
        if signs_out {
            sign_claude_out(&mut app, &db_path);
        } else {
            offer_model(&mut app, &fake, false);
        }
        app.press("id:wf-approve-gate-btn").unwrap();
        let (status, state) = if signs_out {
            (State::NeedsSignIn, "Needs sign-in")
        } else {
            (State::Frozen, "Frozen")
        };
        wait_for_run_saved(&mut app, 1, status);
        assert_eq!(held_before(&db_path), "Review");
        assert_waits_for_its_agent(&app, state);
        assert_eq!(
            shows(&app, "id:wf-held-open-agent >> text:Sign In"),
            signs_out
        );

        // Its Inbox item doesn't suggest it either.
        app.press("id:sidebar-inbox-btn").unwrap();
        press_for(
            &mut app,
            "label:/^Select Run #1 /",
            "id:inbox-held-open-run",
        );
        let texts = app.screen().texts();
        assert!(
            !texts
                .iter()
                .any(|text| text.to_lowercase().contains("restart")),
            "{texts:?}"
        );
        app.press("id:inbox-held-open-run").unwrap();
        app.wait_for_within("id:wf-held-banner", WAIT).unwrap();

        if signs_out {
            app.press_now("id:wf-held-open-agent").unwrap();
            sign_in_with_key(&mut app, &fake);
            app.press_window_close("preferences").unwrap();
        } else {
            offer_model(&mut app, &fake, true);
        }
        app.wait_until_idle().unwrap();
        assert_reviews(&app, DOCS_SETTINGS);
        let now = right_now(&app);
        assert!(
            now.contains("Edit") && now.contains("Keep") && now.contains("Undo"),
            "{now}"
        );
        assert!(
            !now.contains("no longer offers") && !now.contains("isn't signed in"),
            "{now}"
        );
        let previous = if signs_out {
            "isn't signed in"
        } else {
            "no longer offers"
        };
        check_history_and_inbox_after_access_returns(&mut app, "Keep", previous);
        if !signs_out {
            // Losing access again must withdraw the decision without
            // consuming it, even while the run remains on screen.
            offer_model(&mut app, &fake, false);
            app.wait_until_idle().unwrap();
            assert_waits_for_its_agent(&app, "Frozen");
            let now = right_now(&app);
            assert!(
                now.contains("no longer offers") && !now.contains("Keep"),
                "{now}"
            );
            offer_model(&mut app, &fake, true);
            app.wait_until_idle().unwrap();
            assert_reviews(&app, DOCS_SETTINGS);
        }
        assert_eq!(saved_run(&db_path, 1).status, status);
        assert_eq!(fake.prompt_texts(), ["Edit"]);

        if undo {
            undo_after_reading_diff(&mut app);
        } else {
            app.press("id:wf-held-keep-settings").unwrap();
        }
        wait_for_run_saved(&mut app, 1, State::Succeeded);
        assert_eq!(fake.prompt_texts(), ["Edit", "Review"]);
        assert_eq!(repo.join(DOCS_SETTINGS).exists(), !undo);
    }
}

/// A short window shows the decision first. Tab reaches the file below it and Shift-Tab
/// returns to the decision without scrolling by hand.
fn undo_after_reading_diff(app: &mut App) {
    use nsh_core::prelude::{Size, px};

    resize_window_holding(app, "id:rp-page", Size::new(px(960.), px(640.)));
    app.wait_until_idle().unwrap();
    let banner = "id:rp-summary-scroll";
    let undo = "id:wf-held-undo-settings";
    let file = &format!("id:diff-trigger-{DOCS_SETTINGS}");
    let layout = Layout::of(app.screen());
    layout.assert_inside("id:wf-held-keep-settings", banner);
    layout.assert_inside(undo, banner);
    app.tab_to(file);
    app.wait_until_idle().unwrap();
    Layout::of(app.screen()).assert_inside(file, banner);
    for expanded in [false, true] {
        app.press_key("space").unwrap();
        assert_eq!(
            app.screen().accessibility_state(file).unwrap().expanded,
            Some(expanded)
        );
    }
    app.shift_tab_to(undo);
    app.wait_until_idle().unwrap();
    Layout::of(app.screen()).assert_inside(undo, banner);
    app.press_key("space").unwrap();
}

/// Two lanes that change files, `backend` and `docs`, held before `docs`'s Claude step.
/// `backend` has changed the agents' settings in its own copy, and has another agent step to go.
/// `docs` has too, later than `backend`, when `docs_changes`.
struct HeldLanes {
    app: App,
    claude: Fake,
    codex: Fake,
    /// Whether `docs`'s copy had its changed settings as Claude started there.
    claude_saw_change: Arc<Mutex<Vec<bool>>>,
    repo: PathBuf,
    db_path: PathBuf,
    _modules: ModulesInPlace,
    _temp: TempDir,
}

impl HeldLanes {
    fn start(docs_changes: bool) -> Self {
        Self::held_for_agent(docs_changes, false)
    }

    fn held_for_agent(docs_changes: bool, signed_out: bool) -> Self {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo = temp.path().join("checkout");
        let codex = Fake::ready_as("codex", "Codex");
        codex.script(|turn| {
            match turn.text.as_str() {
                "Edit docs" => write_settings(turn, DOCS_SETTINGS),
                "Edit backend" => write_settings(turn, BACKEND_SETTINGS),
                _ => {}
            }
            turn.reply("Done.");
            done()
        });
        let claude = claude_with_model();
        let claude_saw_change = Arc::new(Mutex::new(Vec::new()));
        let saw = Arc::clone(&claude_saw_change);
        claude.script(move |turn| {
            lock(&saw).push(turn.working_dir.join(DOCS_SETTINGS).exists());
            turn.reply("Done.");
            done()
        });
        let modules = with_fakes(&[&claude, &codex]);

        // One step runs at a time, the one waiting longest first: `backend`'s change, `docs`'s
        // first step, `backend`'s shell step, which waits for the test, and then `docs`'s Claude
        // step.
        let (waits, goes) = (temp.path().join("waits"), temp.path().join("goes"));
        let wait = format!(
            "touch '{}'; while [ ! -f '{}' ]; do sleep 0.02; done",
            waits.display(),
            goes.display()
        );
        let docs = if docs_changes {
            "src: bruk.agent, input: {provider: codex, prompt: Edit docs}"
        } else {
            "src: bruk.shell, input: {command: echo ready}"
        };
        let lane_done =
            "{type: final, entry: [{type: bruk.lane, params: {status: ok, value: null}}]}";
        let yaml = format!(
            r#"id: review-it
meta: {{bruk: {{name: review-it, max_parallel_steps: 1}}}}
context: {{result: null}}
initial: lanes
states:
  lanes:
    type: parallel
    states:
      backend:
        initial: EditBackend
        states:
          EditBackend:
            invoke: {{id: edit_backend, src: bruk.agent, input: {{provider: codex, prompt: Edit backend}}, onDone: {{target: WaitBackend}}}}
          WaitBackend:
            invoke: {{id: wait_backend, src: bruk.shell, input: {{command: "{wait}"}}, onDone: {{target: CheckBackend}}}}
          CheckBackend:
            invoke: {{id: check_backend, src: bruk.agent, input: {{provider: codex, prompt: Check backend}}, onDone: {{target: done}}}}
          done: {lane_done}
      docs:
        initial: StartDocs
        states:
          StartDocs:
            invoke: {{id: start_docs, {docs}, onDone: {{target: CheckDocs}}}}
          CheckDocs:
            invoke: {{id: check_docs, src: bruk.agent, input: {{provider: claude, model: {MODEL}, prompt: Check docs}}, onDone: {{target: done}}}}
          done: {lane_done}
    onDone:
      actions: [{{type: bruk.join, params: {{field: result}}}}]
      target: Merge
  Merge:
    invoke: {{id: merge, src: bruk.merge, input: {{block: lanes, lanes: "{{{{ context.result.kept }}}}"}}, onDone: {{target: done}}}}
  done: {{type: final}}
"#
        );
        let mut app = open_checkout_project(&db_path, &repo, &yaml, &["claude", "codex"]);
        start_run(&mut app, "review-it");
        wait_until(&mut app, "the backend lane's shell step", || waits.exists());
        let edits: &[&str] = if docs_changes {
            &["Edit backend", "Edit docs"]
        } else {
            &["Edit backend"]
        };
        assert_eq!(codex.prompt_texts(), edits);
        let state = if signed_out {
            sign_claude_out(&mut app, &db_path);
            State::NeedsSignIn
        } else {
            offer_model(&mut app, &claude, false);
            State::Frozen
        };
        fs::write(goes, "").unwrap();
        wait_for_run_saved(&mut app, 1, state);
        assert_eq!(held_before(&db_path), "CheckDocs");
        assert!(claude.prompt_texts().is_empty());
        assert!(!repo.join(DOCS_SETTINGS).exists());
        assert!(!repo.join(BACKEND_SETTINGS).exists());
        Self {
            app,
            claude,
            codex,
            claude_saw_change,
            repo,
            db_path,
            _modules: modules,
            _temp: temp,
        }
    }

    fn offer_model_again(&mut self) {
        offer_model(&mut self.app, &self.claude, true);
        self.app.wait_until_idle().unwrap();
    }

    /// Once `docs` has gone on, `backend` asks for its own change before its next agent step, and
    /// keeping it finishes the run.
    fn keep_backends_change_and_finish(&mut self) {
        let before = self.codex.prompt_texts();
        assert!(!before.iter().any(|prompt| prompt == "Check backend"));
        wait_for_run_saved(&mut self.app, 1, State::SettingsChanged);
        assert_eq!(held_before(&self.db_path), "CheckBackend");
        assert_eq!(self.claude.prompt_texts(), ["Check docs"]);
        assert_eq!(self.codex.prompt_texts(), before);
        assert_reviews(&self.app, BACKEND_SETTINGS);
        let message = banner_message(&self.app);
        assert!(message.contains("backend"), "{message}");

        self.app.press("id:wf-held-keep-settings").unwrap();
        wait_for_run_saved(&mut self.app, 1, State::Succeeded);
        assert_eq!(
            self.codex.prompt_texts().last().map(String::as_str),
            Some("Check backend")
        );
        assert!(self.repo.join(BACKEND_SETTINGS).exists());
    }
}

/// Only the other lane's copy has changed settings: the run never offers Restart Fresh. With the
/// agent back it offers Resume, saying the other lane's change still waits, and that lane asks for
/// Keep or Undo before its own next agent step.
#[test]
fn another_lanes_settings_change_leaves_resume_and_is_reviewed_in_its_own_lane() {
    let mut lanes = HeldLanes::start(false);
    assert_waits_for_its_agent(&lanes.app, "Frozen");

    lanes.offer_model_again();
    let now = right_now(&lanes.app);
    assert!(now.contains("Resume") && now.contains("backend"), "{now}");
    assert!(!now.contains("no longer offers"), "{now}");
    assert_banner_never_restarts(&lanes.app);
    assert!(shows(&lanes.app, "id:wf-held-resume"));
    assert!(!shows(&lanes.app, "id:wf-held-keep-settings"));
    assert!(!shows(&lanes.app, "id:wf-held-undo-settings"));
    let message = banner_message(&lanes.app);
    assert!(
        message.contains("backend") && message.contains("settings"),
        "the banner mentions the change waiting in lane 'backend': {message}"
    );

    lanes.app.press("id:wf-held-resume").unwrap();
    lanes.keep_backends_change_and_finish();
}

#[test]
fn signing_back_in_updates_the_story_when_only_the_other_lane_needs_review() {
    let mut lanes = HeldLanes::held_for_agent(false, true);
    assert_waits_for_its_agent(&lanes.app, "Needs sign-in");
    assert!(right_now(&lanes.app).contains("signed in"));
    lanes.app.press_now("id:wf-held-open-agent").unwrap();
    sign_in_with_key(&mut lanes.app, &lanes.claude);
    lanes.app.press_window_close("preferences").unwrap();
    lanes.app.wait_until_idle().unwrap();
    assert_banner_never_restarts(&lanes.app);
    assert!(shows(&lanes.app, "id:wf-held-resume"));
    for (key, panel) in [
        ("mod+2", "id:rp-route-scroll"),
        ("mod+3", "id:rp-timeline-scroll"),
        ("mod+4", "id:rp-log"),
        ("mod+1", "id:rp-story-scroll"),
    ] {
        lanes.app.press_key(key).unwrap();
        lanes.app.wait_for(panel).unwrap();
        let text = lanes.app.screen().texts().join(" ").to_lowercase();
        for old in [
            "needs sign-in",
            "sign in",
            "isn't signed in",
            "restart fresh",
        ] {
            assert!(!text.contains(old), "stale action in {panel}: {text}");
        }
        assert!(shows(&lanes.app, "id:wf-held-resume"));
    }
    let now = right_now(&lanes.app);
    assert!(now.contains("Resume") && now.contains("backend"), "{now}");
    check_history_and_inbox_after_access_returns(&mut lanes.app, "Resume", "isn't signed in");
    assert_eq!(saved_run(&lanes.db_path, 1).status, State::NeedsSignIn);
    lanes.app.press("id:wf-held-resume").unwrap();
    lanes.keep_backends_change_and_finish();
}

/// Both lanes changed the agents' settings, the other lane first. With the agent back, the banner
/// shows the change of the lane it is held in, and Keep and Undo act on that one: the other lane's
/// stays as it is, and is asked about next.
#[test]
fn keep_and_undo_act_on_the_held_lanes_change_when_another_lanes_came_first() {
    for undo in [true, false] {
        let mut lanes = HeldLanes::start(true);
        assert_waits_for_its_agent(&lanes.app, "Frozen");

        lanes.offer_model_again();
        assert_reviews(&lanes.app, DOCS_SETTINGS);
        assert!(
            !shows(
                &lanes.app,
                &format!("id:wf-held-settings-diffs >> text:{BACKEND_SETTINGS}")
            ),
            "Keep and Undo don't act on the other lane's change"
        );

        lanes
            .app
            .press(if undo {
                "id:wf-held-undo-settings"
            } else {
                "id:wf-held-keep-settings"
            })
            .unwrap();
        lanes.keep_backends_change_and_finish();
        assert_eq!(*lock(&lanes.claude_saw_change), [!undo]);
        assert_eq!(lanes.repo.join(DOCS_SETTINGS).exists(), !undo);
    }
}

/// The runner can fail after Keep or Undo and before it has the run again, here as its checkpoint
/// can't be saved. The decision isn't reported as made: the run is held as it was, with its Inbox
/// item and the change still waiting, no agent starts, and deciding again goes on with it.
#[test]
fn a_decision_the_runner_cannot_save_leaves_the_run_waiting_for_it() {
    for undo in [true, false] {
        let fake = Fake::ready();
        let _modules = with_fake(&fake);
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo = temp.path().join("checkout");
        fake.script(|turn| {
            if turn.text == "Edit" {
                write_settings(turn, DOCS_SETTINGS);
            }
            turn.reply("Done.");
            done()
        });
        let mut app = open_checkout_project(
            &db_path,
            &repo,
            r#"id: review-it
meta: {bruk: {name: review-it}}
initial: Edit
states:
  Edit:
    invoke: {id: edit, src: bruk.agent, input: {provider: claude, prompt: Edit}, onDone: {target: Review}}
  Review:
    invoke: {id: review, src: bruk.agent, input: {provider: claude, prompt: Review}, onDone: {target: done}}
  done: {type: final}
"#,
            &["claude"],
        );
        start_run(&mut app, "review-it");
        wait_for_run_saved(&mut app, 1, State::SettingsChanged);
        app.wait_for_within("id:wf-held-banner", WAIT).unwrap();
        assert_reviews(&app, DOCS_SETTINGS);
        let choice = if undo {
            "id:wf-held-undo-settings"
        } else {
            "id:wf-held-keep-settings"
        };

        let sql = rusqlite::Connection::open(&db_path).unwrap();
        sql.execute_batch(
            "CREATE TRIGGER refuse_checkpoint BEFORE UPDATE ON workflow_journals
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        app.press(choice).unwrap();
        wait_for_run_saved(&mut app, 1, State::SettingsChanged);
        app.wait_until_idle().unwrap();
        assert_reviews(&app, DOCS_SETTINGS);
        assert_eq!(held_before(&db_path), "Review");
        assert_eq!(fake.prompt_texts(), ["Edit"]);
        assert_eq!(repo.join(DOCS_SETTINGS).exists(), !undo);
        let texts = app.screen().texts();
        assert!(
            texts.iter().any(|text| text.contains("still waits")),
            "{texts:?}"
        );
        assert_eq!(
            texts
                .iter()
                .any(|text| text.contains("Undo had already put the files back")),
            undo,
            "{texts:?}"
        );
        assert!(
            !texts
                .iter()
                .any(|text| text.contains("Undo finished") || text.contains("Kept the agents'")),
            "{texts:?}"
        );
        app.press("id:sidebar-inbox-btn").unwrap();
        press_for(
            &mut app,
            "label:/^Select Run #1 /",
            "id:inbox-held-open-run",
        );
        app.press("id:inbox-held-open-run").unwrap();
        app.wait_for_within("id:wf-held-banner", WAIT).unwrap();

        sql.execute_batch("DROP TRIGGER refuse_checkpoint;")
            .unwrap();
        app.press(choice).unwrap();
        wait_for_run_saved(&mut app, 1, State::Succeeded);
        assert_eq!(fake.prompt_texts(), ["Edit", "Review"]);
        assert_eq!(repo.join(DOCS_SETTINGS).exists(), !undo);
        app.press("id:sidebar-inbox-btn").unwrap();
        app.wait_until_idle().unwrap();
        assert!(!shows(&app, "label:/^Select Run #1 /"));
    }
}

/// Two issues whose runs work in the project's own checkout, one at a time: #7's is held as its first
/// step put a link in place of the agents' settings folder, and #8 waits for it.
struct QueuedCheckout {
    app: App,
    fake: Fake,
    db: ProjectDatabase,
    project: u64,
    db_path: PathBuf,
    repo: PathBuf,
    sql: rusqlite::Connection,
    _modules: ModulesInPlace,
    _temp: TempDir,
}

impl QueuedCheckout {
    fn start() -> Self {
        let fake = Fake::ready();
        fake.script(|turn| {
            if turn.text == "Edit 7" {
                let settings = turn.working_dir.join(".claude");
                fs::remove_dir_all(&settings).unwrap();
                std::os::unix::fs::symlink("elsewhere", settings).unwrap();
            }
            turn.reply("Done.");
            done()
        });
        let modules = with_modules(vec![
            Arc::new(FakeModule(fake.clone())),
            Arc::new(FakeIssuesModule {
                on_list: Some(Arc::new(|mut list| {
                    list.issues
                        .push(Issue::new(8, "Next", "").with_author_trusted(true));
                    Ok(list)
                })),
                ..FakeIssuesModule::new(false)
            }),
        ]);
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo = temp.path().join("checkout");
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        fs::write(
            workflows.join("review-it.yaml"),
            r#"id: review-it
meta: {bruk: {name: review-it, inputs: {issue: {type: issue}}}}
initial: Edit
states:
  Edit:
    invoke: {id: edit, src: bruk.agent, input: {provider: claude, prompt: "Edit {{ inputs.issue.number }}"}, onDone: {target: Review}}
  Review:
    invoke: {id: review, src: bruk.agent, input: {provider: claude, prompt: "Review {{ inputs.issue.number }}"}, onDone: {target: done}}
  done: {type: final}
"#,
        )
        .unwrap();
        fs::create_dir_all(repo.join(".claude")).unwrap();
        fs::write(repo.join(DOCS_SETTINGS), "{}\n").unwrap();
        fs::create_dir_all(repo.join("elsewhere")).unwrap();
        init_repo(&repo);
        let project = add_intake_project(&db_path, "checkout", &repo, "review-it");
        let db = ProjectDatabase::open(&db_path).unwrap();
        let mut settings = db.load_project_settings(project).unwrap().unwrap();
        settings.use_isolated_worktrees = false;
        settings.max_concurrent_runs = 1;
        db.save_project_settings(project, &settings).unwrap();
        let mut app = start_with_claude(db_path.clone());
        sync_intake(&mut app);
        wait_for_run_saved(&mut app, 1, State::SettingsChanged);
        let sql = rusqlite::Connection::open(&db_path).unwrap();
        let mut queued = Self {
            app,
            fake,
            db,
            project,
            db_path,
            repo,
            sql,
            _modules: modules,
            _temp: temp,
        };
        queued.open_from_inbox("id:wf-held-banner");
        queued.assert_still_owns_its_work(&["Edit 7"]);
        queued
    }

    fn open_from_inbox(&mut self, banner: &str) {
        self.app.press("id:sidebar-inbox-btn").unwrap();
        press_for(
            &mut self.app,
            "label:/^Select Run #1 /",
            "id:inbox-held-open-run",
        );
        self.app.press("id:inbox-held-open-run").unwrap();
        self.app.wait_for_within(banner, WAIT).unwrap();
    }

    /// Quits Bruk and opens it again. It lists no issues as it opens: what is queued already is what
    /// these tests are about.
    fn reopen(mut self) -> Self {
        let Self {
            app,
            fake,
            db,
            project,
            db_path,
            repo,
            sql,
            _modules,
            _temp,
        } = self;
        drop(app);
        let mut settings = db.load_project_settings(project).unwrap().unwrap();
        let source = settings.sources.first().unwrap().id.clone();
        // A source that was never listed isn't checked by itself.
        settings
            .sources
            .settings_mut(&source)
            .unwrap()
            .last_synced_at = None;
        db.save_project_settings(project, &settings).unwrap();
        self = Self {
            app: start_with_db(db_path.clone()),
            fake,
            db,
            project,
            db_path,
            repo,
            sql,
            _modules,
            _temp,
        };
        self.app.wait_until_idle().unwrap();
        self
    }

    /// Run #1's issue is still in progress with it, #8 hasn't started, and no agent ran but for
    /// `prompts`.
    #[track_caller]
    fn assert_still_owns_its_work(&mut self, prompts: &[&str]) {
        self.app.wait_until_idle().unwrap();
        assert_eq!(self.fake.prompt_texts(), prompts);
        assert_eq!(self.db.list_all_workflow_runs().unwrap().len(), 1);
        let queue = self
            .db
            .load_project_work_queue(self.project)
            .unwrap()
            .unwrap();
        let item = |number| {
            let mut items = queue.items.iter();
            items.find(|i| i.work_key.number == number).unwrap()
        };
        let stage = factory_github::WorkQueueStage::InProgress;
        assert_eq!((item(7).stage, item(7).run_number), (stage, Some(1)));
        assert_eq!(item(7).run_outcome, None);
        assert_eq!(item(8).run_number, None);
    }

    /// Run #1 finishes, and only then does #8 start, whose own steps change nothing.
    fn finish(mut self) {
        wait_for_run_saved(&mut self.app, 2, State::Succeeded);
        assert_eq!(saved_run(&self.db_path, 1).status, State::Succeeded);
        assert_eq!(
            self.fake.prompt_texts(),
            ["Edit 7", "Review 7", "Edit 8", "Review 8"]
        );
    }
}

/// A worker that couldn't go on with a held run, whose history can't be read either, doesn't end the
/// run (BRUK-924). It's interrupted, with its work item, its files and its Inbox item, and no queued
/// work starts in the checkout with the change. Opened again once its history can be read, it waits
/// for the same decision, which can be made again though Undo had put the folder back already.
#[test]
fn a_decision_with_no_readable_history_keeps_the_run_and_its_work() {
    for undo in [true, false] {
        let mut run = QueuedCheckout::start();
        let choice = if undo {
            "id:wf-held-undo-settings"
        } else {
            "id:wf-held-keep-settings"
        };
        let is_link = |run: &QueuedCheckout| run.repo.join(".claude").is_symlink();
        assert!(is_link(&run));
        run.sql
            .execute_batch(
                "CREATE TRIGGER refuse_checkpoint BEFORE UPDATE ON workflow_journals
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;
                 CREATE TABLE intact AS SELECT rowid AS at, event_json FROM run_events
                 ORDER BY rowid LIMIT 1;
                 UPDATE run_events SET event_json = '{}'
                 WHERE rowid = (SELECT at FROM intact);",
            )
            .unwrap();
        run.app.press(choice).unwrap();
        wait_for_run_saved(&mut run.app, 1, State::Interrupted);
        run.assert_still_owns_its_work(&["Edit 7"]);
        assert_eq!(is_link(&run), !undo);
        assert!(!shows(&run.app, "id:wf-held-restart-fresh"));
        run.open_from_inbox("id:wf-recovery-banner");

        run.sql
            .execute_batch(
                "DROP TRIGGER refuse_checkpoint;
                 UPDATE run_events SET event_json = (SELECT event_json FROM intact)
                 WHERE rowid = (SELECT at FROM intact);",
            )
            .unwrap();
        run = run.reopen();
        assert_eq!(saved_run(&run.db_path, 1).status, State::SettingsChanged);
        run.assert_still_owns_its_work(&["Edit 7"]);
        run.open_from_inbox("id:wf-held-banner");
        assert_reviews(&run.app, DOCS_SETTINGS);
        run.app.press(choice).unwrap();
        wait_until(&mut run.app, "the decision", || {
            saved_run(&run.db_path, 1).status == State::Succeeded
        });
        assert_eq!(is_link(&run), !undo);
        assert_eq!(run.repo.join(DOCS_SETTINGS).exists(), undo);
        run.finish();
    }
}

/// The worker can take the run over, with the decision saved, and fail before it runs anything. The
/// run hasn't ended, so it is interrupted rather than failed, and its work item and checkout stay its
/// own until someone continues it (BRUK-924).
#[test]
fn a_worker_that_stops_as_it_takes_the_run_over_leaves_it_to_be_recovered() {
    let mut run = QueuedCheckout::start();
    run.sql
        .execute_batch(
            "CREATE TABLE taken_over (revision INTEGER);
             CREATE TRIGGER take_over AFTER UPDATE ON workflow_journals
             BEGIN INSERT INTO taken_over VALUES (NEW.revision); END;
             CREATE TRIGGER refuse_checkpoint BEFORE UPDATE ON workflow_journals
             WHEN (SELECT count(*) FROM taken_over) > 0
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    run.app.press("id:wf-held-undo-settings").unwrap();
    wait_for_run_saved(&mut run.app, 1, State::Interrupted);
    run.assert_still_owns_its_work(&["Edit 7"]);
    assert!(run.repo.join(DOCS_SETTINGS).exists());
    let saved = saved_run(&run.db_path, 1);
    let journal = run.db.workflow_journal(run.project, &saved.id).unwrap();
    let host = journal.unwrap().checkpoint().host().clone();
    assert!(host.pending_settings.is_empty(), "the decision is saved");

    run.sql
        .execute_batch("DROP TRIGGER refuse_checkpoint; DROP TRIGGER take_over;")
        .unwrap();
    run.open_from_inbox("id:wf-recovery-banner");
    run.app.press("id:wf-recovery-check").unwrap();
    run.app
        .wait_for_within("id:wf-recovery-continue", WAIT)
        .unwrap();
    run.assert_still_owns_its_work(&["Edit 7"]);
    run.app.press("id:wf-recovery-continue").unwrap();
    run.finish();
}
