//! Automatic starts read the issue again first (BRUK-926). Each flow changes the tracker after a
//! sync has read it, then lets Bruk start the work by itself. It's a Plan's own reuse of project
//! access is covered in `workflows_flows/its_a_plan/automatic_starts.rs`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError},
    time::Duration,
};

use factory_config::{ProjectSettings, ProjectSource};
use factory_github::{ProjectWorkQueue, WorkQueueStage};
use factory_module_api::{
    CancelToken, IssueSourceId, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    issues::{
        Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
        IssueSourceDescriptor, IssueSourceProvider, WorkTarget,
    },
    settings::SettingsSchema,
};
use factory_storage::ProjectDatabase;
use factory_types::{IntakeId, ProjectIntake, ProjectSourceId, WorkKey, WorkKind};
use tempfile::TempDir;

use crate::common::*;

const WAIT: Duration = Duration::from_secs(10);
/// The source most flows use, whose issues are #1 to #3.
const BOARD: &str = "board";
/// A second source, whose only issue is #21.
const OTHER: &str = "other";
/// A qualifier only the tracker can check.
const SPRINT: &str = "sprint";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- What Bruk logs about the queue ----------------------------------------------------------

static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct QueueLog;

impl log::Log for QueueLog {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == "bruk::work_queue"
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            lock(&LOGGED).push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

/// Keeps the queue's log lines from here on. Headless tests leave the system log off.
fn keep_queue_log() {
    static KEPT: Once = Once::new();
    KEPT.call_once(|| {
        log::set_logger(&QueueLog).unwrap();
        log::set_max_level(log::LevelFilter::Info);
    });
}

// ---- A tracker that counts what it is asked --------------------------------------------------

type Change = Box<dyn FnOnce(&mut Board) + Send>;

#[derive(Default)]
struct Board {
    issues: BTreeMap<u32, Issue>,
    /// The issues the tracker says are in the sprint.
    sprint: BTreeSet<u32>,
    lists: usize,
    lookups: Vec<u32>,
    lookups_fail: bool,
    lookups_held: bool,
    /// Happens right after the next list is read, before Bruk has the answer.
    after_list: Option<Change>,
}

#[derive(Clone)]
struct Tracker {
    id: &'static str,
    board: Arc<(Mutex<Board>, Condvar)>,
}

impl Tracker {
    fn new(id: &'static str, numbers: &[u32]) -> Self {
        let board = Board {
            issues: numbers.iter().map(|n| (*n, issue(*n))).collect(),
            ..Board::default()
        };
        Self {
            id,
            board: Arc::new((Mutex::new(board), Condvar::new())),
        }
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        lock(&self.board.0)
    }

    fn edit(&self, number: u32, change: impl FnOnce(&mut Issue)) {
        change(self.board().issues.get_mut(&number).unwrap());
    }

    fn lookups(&self) -> Vec<u32> {
        self.board().lookups.clone()
    }

    fn answer_held_lookups(&self) {
        self.board().lookups_held = false;
        self.board.1.notify_all();
    }

    fn key(&self, number: u32) -> WorkKey {
        WorkKey::new(ProjectSourceId::new(self.id), WorkKind::Issue, number)
    }
}

fn issue(number: u32) -> Issue {
    Issue::new(
        number,
        format!("Issue {number}"),
        format!("https://example.com/{number}"),
    )
    .with_body(format!("Text {number}"))
    .with_label("fix")
    .with_author("ada")
    .with_author_trusted(true)
}

fn close(issue: &mut Issue) {
    issue.state = "CLOSED".into();
    issue.completed_at = Some(chrono::Utc::now().to_rfc3339());
}

impl Module for Tracker {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::new(format!("test.{}", self.id)).unwrap(),
            self.id,
            "1.0.0",
        )
        .with_issue_source(IssueSourceId::from_static(self.id))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(self.clone())]
    }
}

impl IssueSourceProvider for Tracker {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static(self.id), self.id, "TB")
    }

    fn filter_qualifiers(&self, _: WorkKind) -> Vec<IssueFilterQualifier> {
        vec![
            IssueFilterQualifier::new("label", "Has label", "Label"),
            IssueFilterQualifier::new(SPRINT, "In sprint", "Sprint"),
        ]
    }

    fn settings_schema(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new())
    }

    fn list_issues(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        filters: &[IssueFilterClause],
        _: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let mut board = self.board();
        board.lists += 1;
        let by_sprint = filters.iter().any(|clause| clause.qualifier == SPRINT);
        let issues = board
            .issues
            .values()
            .filter(|issue| !by_sprint || board.sprint.contains(&issue.number))
            .cloned()
            .collect();
        if let Some(change) = board.after_list.take() {
            change(&mut board);
        }
        Ok(IssueList::new("acme/board", issues).with_server_filtered(by_sprint))
    }

    fn lookup_work(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        target: WorkTarget,
        _: &CancelToken,
    ) -> Result<Option<Issue>, ModuleError> {
        let mut board = self.board();
        board.lookups.push(target.number);
        if board.lookups_held {
            board = factory_store::wait_outside(|| {
                self.board
                    .1
                    .wait_timeout_while(board, WAIT, |board| board.lookups_held)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            });
        }
        if board.lookups_fail {
            return Err(ModuleError::other("Board unavailable"));
        }
        Ok(board.issues.get(&target.number).cloned())
    }

    fn comment_on_issue(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &str,
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        Ok(())
    }

    fn update_labels(
        &self,
        _: &ModuleContext,
        _: &IssueProject,
        _: WorkTarget,
        _: &[String],
        _: &[String],
        _: &CancelToken,
    ) -> Result<(), ModuleError> {
        Ok(())
    }
}

// ---- A project whose runs wait to be let go --------------------------------------------------

struct Project {
    _modules: ModulesInPlace,
    /// One per issue: its run waits there. Dropped before the folder they are in.
    gates: BTreeMap<u32, Gate>,
    board: Tracker,
    other: Tracker,
    db: ProjectDatabase,
    id: u64,
    name: &'static str,
    temp: TempDir,
}

impl Project {
    /// Starts matching work by itself, one run at a time, from [`BOARD`]'s issues `numbers`. Every
    /// issue labeled `fix` goes to the workflow `fix`; `edit` changes that before it is saved.
    fn new(
        name: &'static str,
        numbers: &[u32],
        edit: impl FnOnce(&mut ProjectSettings, IntakeId),
    ) -> Self {
        keep_queue_log();
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let repo = init_origin_repo(&root.join(name));
        let workflows = repo.join(".agents/bruk/workflows");
        fs::create_dir_all(&workflows).unwrap();
        for workflow in ["fix", "triage"] {
            fs::write(
                workflows.join(format!("{workflow}.yaml")),
                gated_workflow(workflow, &root.display().to_string()),
            )
            .unwrap();
        }
        let gates = [1, 2, 3, 21]
            .map(|n| (n, Gate::new(root.join(format!("{n}.release")))))
            .into();

        let db = ProjectDatabase::open(root.join("bruk.db")).unwrap();
        let id = db.register_project(name, &repo, "trunk", "").unwrap().id;
        let mut settings = ProjectSettings::empty(name, &repo.to_string_lossy(), "trunk");
        settings.sources = Default::default();
        settings.auto_start_matching_work = true;
        settings.max_concurrent_runs = 1;
        let board = add_source(&mut settings, BOARD);
        edit(&mut settings, board);
        db.save_project_settings(id, &settings).unwrap();

        let board = Tracker::new(BOARD, numbers);
        let other = Tracker::new(OTHER, &[21]);
        Self {
            _modules: use_modules(vec![Arc::new(board.clone()), Arc::new(other.clone())]),
            gates,
            board,
            other,
            db,
            id,
            name,
            temp,
        }
    }

    fn open(&self) -> App {
        let mut app = start_with_db(self.path("bruk.db"));
        wait_for_event(&mut app, |event| {
            matches!(event, AppEvent::ModuleHostStarted)
        });
        app.press("id:sidebar-work-queue-1").unwrap();
        app
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn queue(&self) -> ProjectWorkQueue {
        self.db.load_project_work_queue(self.id).unwrap().unwrap()
    }

    /// The issues whose workflow has begun.
    fn started(&self) -> Vec<u32> {
        self.gates
            .keys()
            .copied()
            .filter(|n| self.path(&format!("{n}.started")).exists())
            .collect()
    }

    /// The workflow, title and text issue `number`'s run got. Bruk quotes the text.
    fn run_inputs(&self, number: u32) -> String {
        fs::read_to_string(self.path(&format!("{number}.started")))
            .unwrap()
            .replace('"', "")
    }

    /// Lets the run of `number` end, which frees its slot.
    fn finish(&self, number: u32) {
        self.gates[&number].open();
    }

    /// Waits for `count` runs to have begun in all, and for Bruk to be done around them.
    #[track_caller]
    fn wait_for_starts(&self, app: &mut App, count: usize) {
        app.poll_until(&format!("start number {count}"), WAIT, |_| {
            self.started().len() >= count
        })
        .unwrap();
        app.wait_until_idle().unwrap();
    }

    /// Syncs and waits for issue #1 to take the only slot, the rest waiting in Ready.
    #[track_caller]
    fn start_first(&self, app: &mut App) {
        sync(app);
        self.wait_for_starts(app, 1);
        assert_eq!(self.started(), [1]);
    }

    /// Asserts that a line logged since `since` says issue `number` was not started, for `reason`.
    #[track_caller]
    fn assert_logged(&self, since: usize, number: u32, reason: &str) {
        let project = format!("project={:?}", self.name);
        let issue = format!("issue={number}");
        let logged = lock(&LOGGED)[since..].to_vec();
        assert!(
            logged.iter().any(|line| line.contains(&project)
                && line.split_whitespace().any(|field| field == issue)
                && !line.contains("slot_available")
                && line
                    .split_once("reason=")
                    .is_some_and(|(_, why)| why.contains(reason))),
            "no line says issue {number} was passed over as {reason:?}: {logged:#?}"
        );
    }

    /// #1 runs and #2 and #3 wait. #2 changes in the tracker, then #1's run ends. Asserts that Bruk
    /// looks #2 up, says `reason` in the log and gives #3 the slot, and that a sync afterwards
    /// leaves #2 exactly where the lookup put it. Gives the queue as the lookup left it.
    #[track_caller]
    fn passes_over_two(&self, change: impl FnOnce(&mut Issue), reason: &str) -> ProjectWorkQueue {
        let mut app = self.open();
        self.start_first(&mut app);
        self.board.edit(2, change);
        let since = lock(&LOGGED).len();
        self.finish(1);
        self.wait_for_starts(&mut app, 2);
        assert_eq!(
            self.started(),
            [1, 3],
            "#2 no longer qualifies, so #3 is next"
        );
        assert_eq!(self.board.lookups(), [1, 2, 3], "one lookup for each");
        self.assert_logged(since, 2, reason);

        let after_lookup = self.queue();
        assert_eq!(after_lookup.busy_slots(), 1);
        sync(&mut app);
        let after_sync = self.queue();
        let key = self.board.key(2);
        assert_eq!(after_lookup.work_item(&key), after_sync.work_item(&key));
        assert_eq!(
            unmatched_reason(&after_lookup, &key),
            unmatched_reason(&after_sync, &key)
        );
        after_lookup
    }
}

/// Connects source `id` with an intake that sends issues labeled `fix` to the workflow `fix`.
fn add_source(settings: &mut ProjectSettings, id: &str) -> IntakeId {
    let source = ProjectSourceId::new(id);
    settings
        .sources
        .add(ProjectSource::new(source.clone(), id))
        .unwrap();
    settings
        .sources
        .settings_mut(&source)
        .unwrap()
        .add_working_label = false;
    add_intake(settings, id, "fix", IssueFilterClause::label("fix"))
}

/// Adds an intake below the others that sends `source`'s issues passing `filter` to `workflow`.
fn add_intake(
    settings: &mut ProjectSettings,
    source: &str,
    workflow: &str,
    filter: IssueFilterClause,
) -> IntakeId {
    let mut intake = ProjectIntake::new(
        format!("{source} {workflow}"),
        ProjectSourceId::new(source),
        WorkKind::Issue,
    );
    intake.workflow_name = Some(workflow.into());
    intake.filters.push(filter);
    let id = intake.id;
    settings.intakes.add(intake).unwrap();
    id
}

/// Writes down what the run got as `<issue>.started`, then waits at `<issue>.release`.
fn gated_workflow(name: &str, root: &str) -> String {
    format!(
        r#"id: {name}
meta: {{bruk: {{name: {name}, inputs: {{issue: {{type: issue, required: true}}}}}}}}
initial: Work
states:
  Work:
    invoke:
      id: work
      src: bruk.shell
      input:
        command: |
          printf '%s|%s|%s' '{name}' "$TITLE" "$TEXT" > "{root}/$NUMBER.writing"
          mv "{root}/$NUMBER.writing" "{root}/$NUMBER.started"
          read _ < "{root}/$NUMBER.release"
        env:
          NUMBER: "{{{{ inputs.issue.number }}}}"
          TITLE: "{{{{ inputs.issue.title }}}}"
          TEXT: "{{{{ inputs.issue.body }}}}"
      onDone: {{target: done}}
  done: {{type: final}}
"#
    )
}

fn sync(app: &mut App) {
    app.press("id:wq-header-sync").unwrap();
    app.wait_until_idle().unwrap();
}

/// Syncs `source` alone, from its card in Project Settings.
fn sync_only(app: &mut App, source: &str) {
    app.press_key("mod+shift+,").unwrap();
    app.press(&format!("id:ps-source-sync-btn-{source}"))
        .unwrap();
    app.wait_until_idle().unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
}

fn unmatched_reason(queue: &ProjectWorkQueue, key: &WorkKey) -> Option<String> {
    queue
        .unmatched_issues
        .iter()
        .find(|item| item.work_key == *key)
        .map(|item| item.reason.clone())
}

// ---- The flows -------------------------------------------------------------------------------

#[test]
fn a_start_after_a_sync_and_one_in_a_freed_slot_each_look_up_and_run_the_fresh_issue() {
    let project = Project::new("fresh-text", &[1, 2], |_, _| {});
    project.board.board().after_list = Some(Box::new(|board| {
        let first = board.issues.get_mut(&1).unwrap();
        first.title = "Renamed 1".into();
        first.body = "Rewritten 1".into();
    }));
    let mut app = project.open();
    project.start_first(&mut app);
    assert_eq!(project.board.lookups(), [1], "after the sync");
    assert_eq!(project.run_inputs(1), "fix|Renamed 1|Rewritten 1");

    project.board.edit(2, |second| {
        second.title = "Renamed 2".into();
        second.body = "Rewritten 2".into();
    });
    project.finish(1);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.board.lookups(), [1, 2], "after a slot frees up");
    assert_eq!(project.run_inputs(2), "fix|Renamed 2|Rewritten 2");
}

#[test]
fn a_start_once_its_workflow_is_available_looks_up_and_runs_the_fresh_issue() {
    let project = Project::new("fresh-workflow", &[1], |_, _| {});
    let mut app = project.open();
    let switch_workflow = |app: &mut App| {
        app.press_key("mod+shift+,").unwrap();
        app.press("id:ps-tab-workflows").unwrap();
        app.press("id:ps-workflow-switch-fix").unwrap();
    };
    switch_workflow(&mut app);
    app.press("id:sidebar-work-queue-1").unwrap();
    sync(&mut app);
    app.wait_for("id:wq-card-board-issue-1-waits").unwrap();
    assert_eq!(project.board.lookups(), [0; 0], "it can't start yet");

    project
        .board
        .edit(1, |first| first.title = "Renamed 1".into());
    switch_workflow(&mut app);
    project.wait_for_starts(&mut app, 1);
    assert_eq!(project.board.lookups(), [1]);
    assert_eq!(project.run_inputs(1), "fix|Renamed 1|Text 1");
}

#[test]
fn an_issue_closed_since_the_sync_goes_to_done_and_the_next_one_starts() {
    let project = Project::new("closed-since", &[1, 2, 3], |_, _| {});
    let queue = project.passes_over_two(close, "closed");
    let item = queue.work_item(&project.board.key(2)).unwrap();
    assert_eq!(item.stage, WorkQueueStage::Done);
    assert!(item.completed_in_tracker());
    assert_eq!(item.run_number, None);
}

#[test]
fn an_issue_closed_since_the_sync_starts_when_its_intake_repeats_completed_work() {
    let project = Project::new("closed-repeat", &[1, 2, 3], |settings, intake| {
        settings
            .intakes
            .edit(intake, |row| {
                row.accept_done = true;
                row.include_already_completed = true;
            })
            .unwrap();
    });
    let mut app = project.open();
    project.start_first(&mut app);
    project.board.edit(2, |second| {
        close(second);
        second.title = "Closed 2".into();
    });
    project.finish(1);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.started(), [1, 2]);
    assert_eq!(project.board.lookups(), [1, 2]);
    assert_eq!(project.run_inputs(2), "fix|Closed 2|Text 2");
}

#[test]
fn an_issue_whose_author_lost_trust_since_the_sync_goes_to_unmatched_and_the_next_one_starts() {
    let project = Project::new("untrusted-since", &[1, 2, 3], |_, _| {});
    let queue = project.passes_over_two(|second| second.author_trusted = false, "trusted");
    let key = project.board.key(2);
    assert!(queue.work_item(&key).is_none());
    let reason = unmatched_reason(&queue, &key).unwrap();
    assert!(reason.starts_with("Opened by @ada, not one of"), "{reason}");
}

#[test]
fn an_issue_that_fails_its_filters_since_the_sync_goes_to_unmatched_and_the_next_one_starts() {
    let project = Project::new("unlabeled-since", &[1, 2, 3], |_, _| {});
    let queue = project.passes_over_two(|second| second.labels.clear(), "");
    let key = project.board.key(2);
    assert!(queue.work_item(&key).is_none());
    assert_eq!(
        unmatched_reason(&queue, &key).as_deref(),
        Some("Missing label fix")
    );
}

#[test]
fn an_issue_another_intake_takes_since_the_sync_never_starts_with_the_old_workflow() {
    let project = Project::new("rerouted-since", &[1, 2], |settings, _| {
        add_intake(
            settings,
            BOARD,
            "triage",
            IssueFilterClause::label("triage"),
        );
    });
    let mut app = project.open();
    project.start_first(&mut app);
    project
        .board
        .edit(2, |second| second.labels = vec!["triage".into()]);
    project.finish(1);
    app.poll_until("Bruk to get to #2", WAIT, |_| {
        project.board.lookups().contains(&2) || project.started().contains(&2)
    })
    .unwrap();
    app.wait_until_idle().unwrap();
    let queue = project.queue();
    let item = queue.work_item(&project.board.key(2)).unwrap();
    assert_eq!(item.workflow_name, "triage");
    // Whether it takes the slot now or at the next check, it runs what its new intake says.
    sync(&mut app);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.run_inputs(2), "triage|Issue 2|Text 2");
}

#[test]
fn source_only_filters_keep_the_last_syncs_answer_without_another_search() {
    // The sprint comes first. What isn't in it goes to triage.
    let project = Project::new("sprint-kept", &[1, 2, 3], |settings, intake| {
        settings
            .intakes
            .edit(intake, |row| {
                row.filters
                    .push(IssueFilterClause::raw(SPRINT, "current", false));
            })
            .unwrap();
        add_intake(settings, BOARD, "triage", IssueFilterClause::label("fix"));
    });
    project.board.board().sprint = [1, 2].into();
    let mut app = project.open();
    project.start_first(&mut app);
    let lists = project.board.board().lists;
    assert_eq!(lists, 2, "the sync's list and its search");

    project.finish(1);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.run_inputs(2), "fix|Issue 2|Text 2");
    project.finish(2);
    project.wait_for_starts(&mut app, 3);
    assert_eq!(project.run_inputs(3), "triage|Issue 3|Text 3");
    assert_eq!(project.board.lookups(), [1, 2, 3]);
    assert_eq!(project.board.board().lists, lists, "no search since");
}

#[test]
fn a_failed_lookup_pauses_its_source_until_that_source_syncs_and_leaves_the_slot_to_others() {
    let project = Project::new("lookup-fails", &[1, 2, 3], |settings, _| {
        add_source(settings, OTHER);
    });
    let mut app = project.open();
    // One at a time, so the board's issues are ahead of the other source's.
    sync_only(&mut app, BOARD);
    project.wait_for_starts(&mut app, 1);
    sync_only(&mut app, OTHER);
    assert_eq!(project.started(), [1]);

    let waiting = |stage: &str| {
        let queue = project.queue();
        for number in [2, 3] {
            let item = queue.work_item(&project.board.key(number)).unwrap();
            assert_eq!(
                (item.stage, item.run_number),
                (WorkQueueStage::ReadyForAgents, None),
                "#{number} {stage}"
            );
        }
    };
    project.board.board().lookups_fail = true;
    project.finish(1);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.started(), [1, 21], "the other source has the slot");
    assert_eq!(project.board.lookups(), [1, 2], "#3 isn't tried");
    assert_eq!(project.other.lookups(), [21]);
    waiting("after the failed lookup");

    // Neither a free slot nor another source's sync ends the pause, even with the board back.
    project.board.board().lookups_fail = false;
    project.finish(21);
    wait_for_run_saved(&mut app, 2, factory_core::RunExecutionState::Succeeded);
    app.wait_until_idle().unwrap();
    sync_only(&mut app, OTHER);
    assert_eq!(project.started(), [1, 21]);
    assert_eq!(project.board.lookups(), [1, 2]);
    waiting("while the board is paused");

    sync_only(&mut app, BOARD);
    project.wait_for_starts(&mut app, 3);
    assert_eq!(project.started(), [1, 2, 21]);
    assert_eq!(project.board.lookups(), [1, 2, 2]);
}

#[test]
fn a_slow_lookup_holds_its_slot_and_leaves_the_window_usable() {
    let project = Project::new("slow-lookup", &[1, 2, 3], |settings, _| {
        settings.max_concurrent_runs = 2;
    });
    project.board.board().lookups_held = true;
    let mut app = project.open();
    app.press("id:wq-header-sync").unwrap();
    app.poll_until("a lookup or a start", WAIT, |_| {
        !project.board.lookups().is_empty() || !project.started().is_empty()
    })
    .unwrap();
    assert_eq!(project.started(), [0; 0], "nothing starts unchecked");

    // The window answers, and other syncs find both slots taken.
    app.press("id:sidebar-inbox-btn").unwrap();
    app.wait_for("id:inbox-empty-state").unwrap();
    app.press("id:sidebar-work-queue-1").unwrap();
    let lists = project.board.board().lists;
    sync(&mut app);
    sync(&mut app);
    assert_eq!(project.board.board().lists, lists + 2);
    assert!(project.board.board().lookups_held);
    assert_eq!(project.started(), [0; 0]);
    let asked = project.board.lookups();
    assert!(
        asked == [1] || asked == [1, 2] || asked == [2, 1],
        "{asked:?}"
    );

    project.board.answer_held_lookups();
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.started(), [1, 2]);
    let mut asked = project.board.lookups();
    asked.sort_unstable();
    assert_eq!(asked, [1, 2], "one lookup and one start for each slot");
    assert_eq!(project.db.list_all_workflow_runs().unwrap().len(), 2);
    assert_eq!(project.queue().busy_slots(), 2);
}

#[test]
fn a_manual_start_asks_the_tracker_nothing_while_the_automatic_one_after_it_does() {
    let project = Project::new("by-hand", &[1, 2], |settings, _| {
        settings.auto_start_matching_work = false;
    });
    let mut app = project.open();
    sync(&mut app);
    for number in [1, 2] {
        project
            .board
            .edit(number, |issue| issue.title = format!("Renamed {number}"));
    }
    app.press("id:wq-card-board-issue-1").unwrap();
    app.press("id:wq-inspector-start-now").unwrap();
    project.wait_for_starts(&mut app, 1);
    assert_eq!(project.run_inputs(1), "fix|Issue 1|Text 1", "as synced");
    assert_eq!(project.board.lookups(), [0; 0]);
    assert_eq!(project.board.board().lists, 1);

    app.press_key("mod+shift+,").unwrap();
    app.press("id:ps-auto-start-checkbox").unwrap();
    project.finish(1);
    project.wait_for_starts(&mut app, 2);
    assert_eq!(project.board.lookups(), [2]);
    assert_eq!(project.run_inputs(2), "fix|Renamed 2|Text 2");
}
