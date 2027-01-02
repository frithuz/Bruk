//! Which change to the agents' settings a held run asks about, and what stops Keep, Undo and Restart
//! Fresh from acting on a run that isn't as its record says (BRUK-924).

use super::*;
use crate::runs::spawn::prepare_resume;
use crate::runs::spawn::run_directory;
use crate::state::AppState;
use crate::tests::state_for;
use factory_module_api::definitions::DefinitionBundle;
use factory_runner_api::Runner;
use factory_storage::JournalStore;
use factory_types::AgentSettingsSnapshot;
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Journal, Phase},
    session::Session,
};
use factory_workflows::StepSettingsChange;
use factory_workflows::{WorkflowDef, WorkflowRunViewData, catalog::Catalog, registry::Registry};
use nsh_core::element::Runtime;
use serde_json::json;
use std::path::Path;
use std::{fs, path::PathBuf};

const SETTINGS: &str = ".claude/settings.json";
const BEFORE: &str = "{}\n";
const AFTER: &str = "{\"hooks\": {}}\n";
const RUN: &str = "run-held";

/// What a step of `lane` changed in `dir`, which holds the change.
fn changed(dir: &Path, lane: Option<&str>) -> StepSettingsChange {
    let file = dir.join(SETTINGS);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, BEFORE).unwrap();
    let before = AgentSettingsSnapshot::take(dir);
    fs::write(&file, AFTER).unwrap();
    StepSettingsChange {
        also: vec![],
        step: "Edit".into(),
        agent: "Claude".into(),
        change: before.changes().expect("changed"),
        lane: lane.map(str::to_owned),
        dir: lane.map(|_| dir.to_path_buf()),
    }
}

/// A run of a one-gate workflow held before the step at `path`, with `waiting` in this order.
fn held(root: &Path, path: &str, waiting: Vec<StepSettingsChange>) -> HeldRun {
    let mut waiting = waiting.into_iter();
    let source = "id: check\nmeta: {bruk: {name: Check}}\ninitial: review\nstates: {review: {invoke: {id: approve, src: bruk.gate, input: {prompt: Review}}}}";
    let record: HeldRunRecord = serde_json::from_value(json!({
        "task": "Check",
        "workflow": WorkflowDef::parse_yaml(
            "check",
            source,
            factory_workflows::definitions::DefinitionOrigin::BuiltIn,
            "check.yaml",
        )
        .unwrap(),
        "before_step": {"index": 0, "title": "Review", "path": path},
        "ahead": [],
        "resume": {
            "working_dir": root,
            "branch_name": "",
            "is_isolated_worktree": false,
            "next_step_index": 0,
            "total_tokens": 0,
            "total_cost_micros": 0,
            "cost_is_estimate": false,
            "estimated_cost_micros": 0,
            "elapsed_ms": 0,
            "pending_settings": waiting.next(),
            "other_settings": waiting.collect::<Vec<_>>(),
        },
    }))
    .unwrap();
    let mut view = WorkflowRunViewData::empty("web", "Check");
    view.execution_state = RunExecutionState::Frozen;
    HeldRun {
        saved: PersistedWorkflowRun {
            id: RUN.into(),
            project_id: 1,
            project_name: "web".into(),
            workflow_id: "check".into(),
            workflow_name: "Check".into(),
            run_number: 1,
            status: RunExecutionState::Frozen,
            provider: "Claude".into(),
            work_key: None,
            branch_name: String::new(),
            total_tokens: 0,
            total_cost_micros: 0,
            duration_ms: 0,
            summary: "Frozen before step 'Review'".into(),
            view,
            started_at: 1,
            finished_at: Some(2),
        },
        record,
        checkpoint_waits: false,
    }
}

fn agent(step_id: &str, title: &str) -> AgentStepRef {
    AgentStepRef {
        step_id: step_id.into(),
        title: title.into(),
        agent: StepAgent {
            provider: default_provider(),
            model: None,
        },
    }
}

/// Keep and Undo act on the change in a folder the runner found the held step would load, and on
/// no other: a sibling lane whose copy's name reads like the held lane's keeps its own.
#[test]
fn the_change_to_review_is_in_a_folder_the_runner_recorded() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("web");
    let docs = temp.path().join("lane-lanes-docs");
    let sibling = temp.path().join("lane-lanes-docs-check");
    let in_root = changed(&root, None);
    let in_docs = changed(&docs, Some("docs"));
    let in_sibling = changed(&sibling, Some("docs-check"));
    let path = "lanes/docs/check/review";
    let recorded = |waiting: &[&StepSettingsChange], dirs: &[&PathBuf]| {
        let mut run = held(&root, path, waiting.iter().copied().cloned().collect());
        let resume = run.record.resume.as_mut().unwrap();
        resume.lane_copies = vec![sibling.clone(), docs.clone()];
        resume.settings_dirs = Some(dirs.iter().copied().cloned().collect());
        run
    };

    let run = recorded(&[&in_sibling], &[&root, &docs]);
    assert!(run.reviewed_settings().is_none() && run.settings_wait());

    let run = recorded(&[&in_sibling, &in_docs], &[&root, &docs]);
    assert_eq!(run.reviewed_settings(), Some(&in_docs));
    let undone = run.settle_settings(true).unwrap();
    assert_eq!(fs::read_to_string(docs.join(SETTINGS)).unwrap(), BEFORE);
    assert_eq!(fs::read_to_string(sibling.join(SETTINGS)).unwrap(), AFTER);
    assert_eq!(undone.waiting_settings().collect::<Vec<_>>(), [&in_sibling]);
    assert!(undone.reviewed_settings().is_none() && undone.settings_wait());

    // The run's own files count for a step in a lane too.
    let run = recorded(&[&in_sibling, &in_root], &[&root, &docs]);
    assert_eq!(run.reviewed_settings(), Some(&in_root));
    // A step of another kind loads none.
    let run = recorded(&[&in_root], &[]);
    assert!(run.reviewed_settings().is_none() && run.settings_wait());
}

/// A record an older Bruk saved names only the copies' folders. It asks about a change only when
/// that is surely the held step's. With any doubt Resume is offered instead, and the runner checks.
#[test]
fn an_older_record_never_guesses_between_lanes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("web");
    let copy = |name: &str| temp.path().join(name);
    let in_root = changed(&root, None);
    let in_docs = changed(&copy("lane-lanes-docs"), Some("docs"));
    let in_sibling = changed(&copy("lane-lanes-docs-check"), Some("docs-check"));
    let in_numbered = changed(&copy("lane-lanes-docs-2"), Some("docs-2"));
    let older = |waiting: &[&StepSettingsChange], copies: &[&str]| {
        let mut run = held(
            &root,
            "lanes/docs/check/review",
            waiting.iter().copied().cloned().collect(),
        );
        run.record.ahead = vec![agent("review", "Review")];
        run.record.resume.as_mut().unwrap().lane_copies = copies.iter().map(|n| copy(n)).collect();
        run
    };
    let both = ["lane-lanes-docs-check", "lane-lanes-docs"];

    assert_eq!(older(&[&in_sibling], &both).reviewed_settings(), None);
    assert_eq!(
        older(&[&in_sibling, &in_docs], &both).reviewed_settings(),
        Some(&in_docs)
    );
    assert_eq!(
        older(&[&in_sibling, &in_root], &both).reviewed_settings(),
        Some(&in_root)
    );
    // `lane-lanes-docs-2` can be lane `docs-2`'s copy, or a second one of lane `docs`.
    let numbered = ["lane-lanes-docs", "lane-lanes-docs-2"];
    assert_eq!(older(&[&in_numbered], &numbered).reviewed_settings(), None);
    assert_eq!(older(&[&in_docs], &numbered).reviewed_settings(), None);

    // A shell step that shares its id with an agent step of a composite loads none.
    let mut run = older(&[&in_root], &[]);
    run.record.ahead = vec![agent("review", "Review the plan")];
    assert_eq!(run.reviewed_settings(), None);

    // Held for a change: the only one there is, or else none that isn't surely the step's.
    let mut run = older(&[&in_sibling], &both);
    run.record.settings_changed = true;
    assert_eq!(run.reviewed_settings(), Some(&in_sibling));
    let mut run = older(&[&in_sibling, &in_numbered], &numbered);
    run.record.settings_changed = true;
    assert_eq!(run.reviewed_settings(), None);
    assert!(run.settings_wait());
}

/// Bruk with the run of [`held`] in project `web`, its checkpoint as `host` leaves it.
struct Saved {
    _temp: tempfile::TempDir,
    root: PathBuf,
    change: StepSettingsChange,
}

fn saved(edit: impl FnOnce(&Path, &mut HeldRun, &mut HostState, &Path)) -> Saved {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("web");
    let change = changed(&root, None);
    let db_path = temp.path().join("factory.db");
    let project = ProjectDatabase::open(&db_path)
        .unwrap()
        .register_project("web", &root, "main", "")
        .unwrap();
    let mut s: AppState = state_for(&db_path);
    let run_dir = run_directory(&s.core, RUN).unwrap();
    let mut run = held(&root, "review/approve", vec![change.clone()]);
    let mut host = HostState {
        working_dir: root.clone(),
        task: "Check".into(),
        pending_settings: vec![change.clone()],
        ..Default::default()
    };
    run.record.resume.as_mut().unwrap().settings_dirs = Some(vec![root.clone()]);
    edit(temp.path(), &mut run, &mut host, &run_dir);

    global::<Option<Arc<dyn Runner>>>().set(Some(Arc::new(factory_runner::LocalRunner)));
    let db = s.core.db.clone().unwrap();
    run.saved.project_id = project.id;
    let store = JournalStore::new(db, project.id).with_initial(run.saved.clone());
    let definitions = DefinitionBundle::new().with_workflow("check", &run.record.workflow.source);
    let catalog = Catalog::load(None, &definitions, &[], Registry::default());
    let session = Session::start(
        catalog.freeze("check").unwrap(),
        &catalog.registry,
        RUN,
        json!({}),
        0,
    )
    .unwrap();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    journal
        .commit(&session, &host, Phase::Held, &store, &[])
        .unwrap();
    s.held.runs.insert(RUN.into(), run);
    update_app_state(|app| app.set(s));
    Saved {
        _temp: temp,
        root,
        change,
    }
}

fn shown_run() -> HeldRun {
    held_runs().with_untracked(|held| held.runs.get(RUN).cloned().expect("still held"))
}

fn said() -> String {
    shell().with_untracked(|shell| shell.status_message.clone().unwrap_or_default())
}

/// Has the run be a pull request's, in its own worktree, where another branch is checked out now.
fn on_another_branch(temp: &Path, run: &mut HeldRun, host: &mut HostState, run_dir: &Path) {
    let git = |dir: &Path, args: &[&str]| {
        let identity = ["-c", "user.name=T", "-c", "user.email=t@example.com"];
        let out = std::process::Command::new("git")
            .args(identity)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let root = temp.join("web");
    let worktree = run_dir.join(factory_runner_api::RUN_WORKTREE_DIR);
    fs::create_dir_all(run_dir).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    git(&root, &["commit", "--quiet", "--allow-empty", "-m", "init"]);
    let path = worktree.to_str().unwrap();
    git(
        &root,
        &["worktree", "add", "--quiet", "-b", "agent/pr-7", path],
    );
    changed(&worktree, None);
    git(&worktree, &["checkout", "--quiet", "-b", "unrelated"]);
    let pull = factory_module_api::issues::PullRequest::new(
        "topic",
        "main",
        "",
        false,
        "refs/pull/7/head",
    );
    host.pull_request = Some(pull.clone());
    host.working_dir = worktree.clone();
    host.is_isolated_worktree = true;
    host.branch_name = "agent/pr-7".into();
    run.record.pull_request = Some(pull);
    let resume = run.record.resume.as_mut().unwrap();
    resume.settings_dirs = Some(vec![worktree.clone()]);
    resume.working_dir = worktree;
    resume.is_isolated_worktree = true;
    resume.branch_name = "agent/pr-7".into();
}

/// Undo checks that the run can go on, and that the change is the checkpoint's own, before it puts
/// any file back. Otherwise the files and the waiting change stay as they are.
#[test]
fn undo_writes_nothing_unless_the_checkpoint_has_the_change_in_the_runs_own_folders() {
    type Edit = fn(&Path, &mut HeldRun, &mut HostState, &Path);
    let cases: [(&str, Edit, &str); 9] = [
        (
            "settled already",
            |_, _, host, _| host.pending_settings.clear(),
            "no longer waits for this change",
        ),
        (
            "another folder's",
            |temp, run, host, _| {
                let elsewhere = temp.join("elsewhere");
                let change = changed(&elsewhere, Some("docs"));
                host.pending_settings = vec![change.clone()];
                let resume = run.record.resume.as_mut().unwrap();
                resume.pending_settings = Some(change);
                resume.settings_dirs = Some(vec![elsewhere]);
            },
            "no longer waits for this change",
        ),
        (
            "a moved checkout",
            |temp, _, host, _| host.working_dir = temp.join("moved"),
            "Restore the original run folder",
        ),
        (
            "a record of another checkout",
            |temp, run, _, _| {
                let elsewhere = temp.join("elsewhere");
                changed(&elsewhere, None);
                let resume = run.record.resume.as_mut().unwrap();
                resume.settings_dirs = Some(vec![elsewhere.clone()]);
                resume.working_dir = elsewhere;
            },
            "no longer waits for this change",
        ),
        (
            "a worker still has it",
            |_, _, _, run_dir| {
                fs::create_dir_all(run_dir).unwrap();
                let lock = fs::File::create(run_dir.join(".worker.lock")).unwrap();
                lock.try_lock().unwrap();
                // Held until the test's process ends.
                std::mem::forget(lock);
            },
            "previous worker is still active",
        ),
        (
            "a pull request's worktree on another branch",
            on_another_branch,
            "isolated worktree or branch has changed",
        ),
        (
            "that worktree, with a record that doesn't say it's a pull request's",
            |temp, run, host, run_dir| {
                on_another_branch(temp, run, host, run_dir);
                run.record.pull_request = None;
            },
            "isolated worktree or branch has changed",
        ),
        (
            "lanes that aren't the run's own",
            |temp, _, host, _| {
                let elsewhere = temp.join("elsewhere");
                fs::create_dir_all(&elsewhere).unwrap();
                // What taking a tree with this folder as the run's would remove.
                fs::write(elsewhere.join("undo.index"), "mine").unwrap();
                host.lane_state = Some(json!({
                    "root": elsewhere,
                    "checkout": host.working_dir,
                    "blocks": {"lanes": {
                        "visit": "1", "parent": host.working_dir, "start": "0",
                        "copies": {}, "stopped": [], "merge": null,
                    }},
                    "retired": [],
                }));
            },
            "aren't this run's own",
        ),
        (
            "a lane that copied it before it was settled",
            |_, _, host, run_dir| {
                let copy = run_dir.join("lane-lanes-docs");
                changed(&copy, None);
                let lane = json!({
                    "block": "lanes", "lane": "docs", "dir": copy, "start": "0",
                });
                host.lane_copies = vec![serde_json::from_value(lane.clone()).unwrap()];
                host.lane_state = Some(json!({
                    "root": run_dir,
                    "checkout": host.working_dir,
                    "blocks": {"lanes": {
                        "visit": "1", "parent": host.working_dir, "start": "0",
                        "copies": {"docs": lane}, "stopped": [], "merge": null,
                    }},
                    "retired": [],
                }));
            },
            "in lane 'docs' have it too",
        ),
    ];
    for (case, edit, why) in cases {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let saved = saved(edit);
        let before = shown_run().record;
        let waiting = shown_run().reviewed_settings().cloned().expect(case);
        undo_held_run_settings(RUN);
        assert!(said().contains(why), "{case}: {}", said());
        let resume = before.resume.as_ref().unwrap();
        let dir = waiting.dir_or(&resume.working_dir);
        assert_eq!(
            fs::read_to_string(saved.root.join(SETTINGS)).unwrap(),
            AFTER,
            "{case}"
        );
        assert_eq!(
            fs::read_to_string(dir.join(SETTINGS)).unwrap(),
            AFTER,
            "{case}"
        );
        assert_eq!(shown_run().record, before, "{case}");
        let scratch = saved._temp.path().join("elsewhere/undo.index");
        if case.starts_with("lanes") {
            assert_eq!(fs::read_to_string(scratch).unwrap(), "mine");
        }
    }

    // With nothing in the way, the same checks let it go on.
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let saved = saved(|_, _, _, _| {});
    let run = shown_run();
    let prepared =
        prepare_resume(run.settle_settings(false).unwrap(), Some(&saved.change)).unwrap();
    prepared.check_settings(&saved.change, true).unwrap();
    prepared.claim_workspace().unwrap().unlock().unwrap();

    // Once its checkpoint has moved on, what was prepared no longer counts.
    let db = core().with_untracked(|core| core.db.clone()).unwrap();
    let project = run.saved.project_id;
    let store = JournalStore::new(Arc::clone(&db), project);
    let journal = db.lock().unwrap().workflow_journal(project, RUN).unwrap();
    journal.unwrap().stop_held(&store, &[]).unwrap();
    let error = prepared.claim_workspace().unwrap_err();
    assert!(error.contains("its checkpoint has changed"), "{error}");
    assert_eq!(
        fs::read_to_string(saved.root.join(SETTINGS)).unwrap(),
        AFTER
    );
}

/// Restart Fresh can wait for its accounts to be confirmed. By then the run may wait for a change, by
/// its record or by its checkpoint alone, or be held for something else, and no new run starts.
#[test]
fn a_confirmed_restart_starts_nothing_once_the_hold_has_changed() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Since {
        Nothing,
        RecordWaits,
        CheckpointWaits,
        AnotherStep,
    }
    const CHANGED: &str = "The run changed. Open it and check what it needs.";
    for since in [
        Since::Nothing,
        Since::RecordWaits,
        Since::CheckpointWaits,
        Since::AnotherStep,
    ] {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let saved = saved(|_, run, host, _| {
            run.record.resume.as_mut().unwrap().pending_settings = None;
            // Each case leaves only what it is about to refuse for.
            if since != Since::CheckpointWaits {
                host.pending_settings.clear();
            }
        });
        let asked = shown_run();
        assert!(!asked.settings_wait());
        held_runs().update(|held| {
            let record = &mut held.runs.get_mut(RUN).unwrap().record;
            match since {
                Since::RecordWaits => {
                    record.resume.as_mut().unwrap().other_settings = vec![saved.change.clone()];
                }
                Since::AnotherStep => record.before_step.title = "Another step".into(),
                Since::Nothing | Since::CheckpointWaits => {}
            }
        });
        let now = shown_run().record;
        restart_confirmed(RUN, &asked.record, AccountChoices::default());
        if since == Since::Nothing {
            // It goes on to start one, which this project has no such workflow for.
            assert_ne!(said(), CHANGED);
            assert!(!said().is_empty());
            continue;
        }
        assert_eq!(said(), CHANGED, "{since:?}");
        assert_eq!(shown_run().record, now, "{since:?}");
        let db = core().with_untracked(|core| core.db.clone()).unwrap();
        let runs = || db.lock().unwrap().list_all_workflow_runs().unwrap().len();
        assert_eq!(runs(), 1, "{since:?}: no new run was started");

        // Asked for directly, it refuses while a change waits too.
        if since != Since::AnotherStep {
            restart_held_run_fresh(RUN);
            assert_eq!(shown_run().record, now, "{since:?}");
            assert!(said().contains("A fresh run could load"), "{}", said());
            assert_eq!(runs(), 1, "{since:?}");
        }
    }
}

/// What a run offers goes by its checkpoint too. When a change waits only there, or it can't be
/// compared as Bruk opens, neither the banner nor the Inbox has people start it again, and Resume
/// stays. Once it's known that nothing waits, they do (BRUK-924).
#[test]
fn a_fresh_run_is_offered_only_when_the_checkpoint_has_no_change_waiting() {
    let offers = |run: &HeldRun| {
        let banner = core().with_untracked(|core| run.banner(core));
        assert!(
            banner.can_resume && !banner.offers_keep_or_undo,
            "{banner:?}"
        );
        let texts = [banner.message, run.attention_request().timeout_footer];
        let suggests = texts.iter().any(|text| text.contains("restart"));
        assert_eq!(banner.offers_restart_fresh, suggests, "{texts:?}");
        suggests
    };
    for (waits, readable) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("waits={waits} readable={readable}");
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let saved = saved(|_, run, host, _| {
            run.record.resume.as_mut().unwrap().pending_settings = None;
            if !waits {
                host.pending_settings.clear();
            }
        });
        let db = core().with_untracked(|core| core.db.clone()).unwrap();
        let run = shown_run();
        let id = {
            let db = db.lock().unwrap();
            db.save_workflow_run(&run.saved).unwrap();
            db.save_workflow_run_hold(RUN, Some(&run.record)).unwrap();
            run.saved.project_id
        };
        let sql = rusqlite::Connection::open(saved._temp.path().join("factory.db")).unwrap();
        if !readable {
            sql.execute_batch("ALTER TABLE workflow_journals RENAME TO unreadable")
                .unwrap();
            assert!(db.lock().unwrap().workflow_journal(id, RUN).is_err());
            // Opened with no way to compare it, the run is still there as it was saved.
            let opened = HeldRuns::load(Some(&db));
            assert!(opened.recovery_read_failed, "{case}");
            assert!(!offers(&opened.runs[RUN]), "{case}");
            sql.execute_batch("ALTER TABLE unreadable RENAME TO workflow_journals")
                .unwrap();
        }
        inbox().update(|inbox| drop(inbox.file_held_run(&run)));
        // Checked again as someone asks for it, and what is offered follows.
        let checked = recheck_held_run(RUN).unwrap();
        assert_eq!(offers(&checked), !waits, "{case}");
        assert_eq!(offers(&shown_run()), !waits, "{case}");
        let footer = inbox().with_untracked(|inbox| inbox.inbox.pending[0].timeout_footer.clone());
        assert_eq!(footer.contains("restart"), !waits, "{case}: {footer}");

        // So does a run whose pull request couldn't be checked out.
        let mut run = shown_run();
        run.record.checkout_attempts = Some(1);
        let banner = core().with_untracked(|core| run.banner(core));
        assert!(banner.retries_checkout);
        assert_eq!(banner.offers_restart_fresh, !waits, "{case}");
        assert_eq!(banner.message.contains("Restart Fresh"), !waits, "{case}");
        let footer = run.attention_request().timeout_footer;
        assert_eq!(footer.contains("restart"), !waits, "{case}: {footer}");
    }
}

/// Going on with a run never drops a change its checkpoint has waiting, even when its record lacks
/// it: only the one someone kept or undid stops waiting.
#[test]
fn going_on_keeps_every_change_the_checkpoint_has_but_the_settled_one() {
    for settles in [false, true] {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut unseen = None;
        let saved = saved(|temp, run, host, _| {
            let sibling = changed(&temp.join("elsewhere"), Some("docs"));
            host.pending_settings.insert(0, sibling.clone());
            unseen = Some(sibling);
            if !settles {
                run.record.resume.as_mut().unwrap().pending_settings = None;
            }
        });
        let unseen = unseen.unwrap();
        let run = shown_run();
        let (run, settled, expected) = if settles {
            let kept = run.settle_settings(false).unwrap();
            (kept, Some(&saved.change), vec![&unseen])
        } else {
            (run, None, vec![&unseen, &saved.change])
        };
        let prepared = prepare_resume(run, settled).unwrap();
        assert_eq!(prepared.waiting_settings(), expected);

        // By its checkpoint alone, no fresh run starts either.
        if !settles {
            let asked = shown_run().record;
            assert!(!shown_run().settings_wait());
            restart_held_run_fresh(RUN);
            restart_confirmed(RUN, &asked, AccountChoices::default());
            assert_eq!(said(), "The run changed. Open it and check what it needs.");
            let db = core().with_untracked(|core| core.db.clone()).unwrap();
            let runs = db.lock().unwrap().list_all_workflow_runs().unwrap();
            assert_eq!(runs.len(), 1);
        }
    }
}

/// An Undo that can't put every file back says which it did. The change still waits, whole, and a
/// second Undo finishes it, permissions included.
#[cfg(unix)]
#[test]
fn an_undo_that_stops_partway_says_so_and_can_be_tried_again() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    const HOOK: &str = ".codex/hooks/run.sh";
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let saved = saved(|temp, run, host, _| {
        let root = temp.join("web");
        let hook = root.join(HOOK);
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "before").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o750)).unwrap();
        fs::write(root.join(SETTINGS), BEFORE).unwrap();
        let snapshot = AgentSettingsSnapshot::take(&root);
        fs::write(&hook, "after").unwrap();
        fs::write(root.join(SETTINGS), AFTER).unwrap();
        let mut change = host.pending_settings.remove(0);
        change.change = snapshot.changes().unwrap();
        host.pending_settings.push(change.clone());
        run.record.resume.as_mut().unwrap().pending_settings = Some(change);
    });
    let before = shown_run().record;
    let hooks = saved.root.join(".codex/hooks");
    let moved = saved.root.join("moved");
    fs::rename(&hooks, &moved).unwrap();
    symlink(&moved, &hooks).unwrap();

    undo_held_run_settings(RUN);
    let message = said();
    assert!(message.contains(&format!("put back `{HOOK}`")), "{message}");
    let partly = format!("As before the change now: `{SETTINGS}`. The run still waits");
    assert!(message.contains(&partly), "{message}");
    assert_eq!(shown_run().record, before);
    let read = |path: &Path| fs::read_to_string(path).unwrap();
    assert_eq!(read(&saved.root.join(SETTINGS)), BEFORE);
    assert_eq!(read(&moved.join("run.sh")), "after");

    fs::remove_file(&hooks).unwrap();
    fs::rename(&moved, &hooks).unwrap();
    let undone = shown_run().settle_settings(true).unwrap();
    assert!(!undone.settings_wait());
    let hook = saved.root.join(HOOK);
    assert_eq!(read(&hook), "before");
    let mode = fs::metadata(&hook).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o750);
}

/// Bruk can quit after a run is held again and before it saves that hold, with the earlier one still
/// in its record. Opening again goes by the checkpoint: every change waits, and nothing that was
/// answered in a hold that is current is lost.
#[test]
fn a_hold_the_checkpoint_has_moved_past_is_rebuilt_as_bruk_opens() {
    use factory_runner_api::{RunHoldReport, resume_info};
    // The last two cases have identical pending files. Only the latest
    // hold report can say whether the step is still the same.
    for (earlier_count, current) in [(0, false), (1, false), (2, false), (2, true)] {
        let case = format!("earlier_count={earlier_count} current={current}");
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("web");
        let first = changed(&root, None);
        let second = changed(&temp.path().join("lane-lanes-docs"), Some("docs"));
        let db_path = temp.path().join("factory.db");
        let db = ProjectDatabase::open(&db_path).unwrap();
        let project = db.register_project("web", &root, "main", "").unwrap();
        let waiting = [first.clone(), second.clone()][..earlier_count].to_vec();
        let mut run = held(&root, "review/approve", waiting);
        run.saved.project_id = project.id;
        let answer = factory_workflows::GateAnswer::Approve { note: None };
        let resume = run.record.resume.as_mut().unwrap();
        resume.gate_answers.insert("gate".into(), answer);

        let host = HostState {
            working_dir: root.clone(),
            task: "Check".into(),
            held_reason: Some(RunExecutionState::Frozen),
            pending_settings: vec![first.clone(), second.clone()],
            ..Default::default()
        };
        let mut before = run.record.before_step.clone();
        let mut resume = resume_info(&host);
        if current {
            resume = run.record.resume.clone().unwrap();
            resume.gate_answers.clear();
        } else {
            before.title = "Second review".into();
        }
        let hold = AgentHold {
            needs_sign_in: false,
            cause: "Claude isn't added".into(),
        };
        let report = RunHoldReport {
            checkout_attempts: None,
            before,
            blocked: agent("review", "Review"),
            hold,
            ahead: vec![],
            quiet: None,
            quiet_subagents: vec![],
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
            resume: Some(resume),
        };
        let mut earlier = report.clone();
        earlier.before = run.record.before_step.clone();
        earlier.resume = run.record.resume.clone();
        let events = [
            RunnerEvent::RunHeld {
                report: Box::new(earlier),
            },
            RunnerEvent::RunHeld {
                report: Box::new(report),
            },
            RunnerEvent::RunFinished {
                workflow_started: true,
                failed_step_index: None,
                status: RunExecutionState::Frozen,
                total_duration_ms: 1,
                total_tokens: 0,
                total_cost_micros: 0,
                cost_is_estimate: false,
                estimated_cost_micros: 0,
                cost_unreported: false,
                summary: "Frozen again".into(),
                error: None,
            },
        ]
        .map(|event| event.to_history_json().unwrap());
        let source = &run.record.workflow.source;
        let definitions = DefinitionBundle::new().with_workflow("check", source);
        let catalog = Catalog::load(None, &definitions, &[], Registry::default());
        let frozen = catalog.freeze("check").unwrap();
        let session = Session::start(frozen, &catalog.registry, RUN, json!({}), 0).unwrap();
        let db = Arc::new(Mutex::new(db));
        let store = JournalStore::new(Arc::clone(&db), project.id).with_initial(run.saved.clone());
        let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
        journal
            .commit(&session, &host, Phase::Held, &store, &events)
            .unwrap();
        let hold = Some(&run.record);
        db.lock()
            .unwrap()
            .save_workflow_run_hold(RUN, hold)
            .unwrap();

        // Opening twice reads the same: what was rebuilt is saved.
        for _ in 0..2 {
            let held = HeldRuns::load(Some(&db));
            assert!(held.interrupted.is_empty(), "{case}");
            let opened = &held.runs[RUN];
            if current {
                assert_eq!(opened.record, run.record, "{case}");
                continue;
            }
            let waiting: Vec<_> = opened.waiting_settings().collect();
            assert_eq!(waiting, [&first, &second], "{case}");
            assert!(opened.settings_wait(), "{case}");
            assert_eq!(opened.record.before_step.title, "Second review", "{case}");
            assert_eq!(opened.saved.summary, "Frozen again", "{case}");
        }
    }
}

/// A control from an earlier render can fire after access changes. Recheck the
/// live hold at the action, both before access returns and after it returns.
#[test]
fn stale_settings_and_resume_actions_cannot_skip_review() {
    let runtime = Runtime::default();
    let _entered = runtime.enter();
    let saved = saved(|_, run, _, _| {
        run.record.ahead = vec![agent("approve", "Review")];
    });
    let before = shown_run().record;
    let banner = || core().with_untracked(|core| shown_run().banner(core));
    assert_eq!(banner().state, RunExecutionState::Frozen);
    assert!(!banner().offers_keep_or_undo);
    for decide in [keep_held_run_settings, undo_held_run_settings] {
        decide(RUN);
        assert_eq!(shown_run().record, before);
        assert_eq!(
            fs::read_to_string(saved.root.join(SETTINGS)).unwrap(),
            AFTER
        );
    }

    core().update(|core| {
        core.preferences.add_agent_account(&default_provider());
    });
    assert!(banner().offers_keep_or_undo);
    assert!(!banner().can_resume);
    resume_held_run(RUN);
    assert_eq!(shown_run().record, before);
    assert_eq!(
        fs::read_to_string(saved.root.join(SETTINGS)).unwrap(),
        AFTER
    );
}
