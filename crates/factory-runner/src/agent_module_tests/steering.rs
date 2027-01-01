//! Which agent step gets a steering note whose first step gave it back unused, as the run was
//! paused or held before its prompt was sent (BRUK-925). Every run here is kept in Bruk's database
//! and goes on from there with a new module host, as after a restart.

use std::sync::{Barrier, OnceLock};

use super::*;
use crate::chart::{Launch, resume_info, spawn};
use factory_storage::{JournalStore, ProjectDatabase};

const NOTE: &str = "Only touch the parser";

/// The numbers the steps get: the gate `ready` is the first, and the lanes' steps follow it in lane
/// order.
const FIRST: usize = 1;
const SECOND: usize = 2;

/// Why both lanes' steps end after they took their notes and before either prompt is sent.
#[derive(Clone, Copy, Debug)]
enum Exit {
    /// Paused as their sessions open.
    Pause,
    /// Paused once a step has last looked, as its prompt is about to be sent.
    PauseAtPrompt,
    /// Paused while they wait for Bruk's agents to start.
    PauseAtStart,
    /// Held as neither session opens for its model.
    Hold,
    /// The first step holds the run while the second offers Try Again.
    HoldBesideTryAgain,
    /// The first step holds the run while the second offers Start Without It.
    HoldBesideStartWithout,
    /// Held as their module is turned off while they wait for Bruk's agents to start.
    HoldAtStart,
}

impl Exit {
    fn state(self) -> RunExecutionState {
        match self {
            Self::Pause | Self::PauseAtPrompt | Self::PauseAtStart => RunExecutionState::Paused,
            _ => RunExecutionState::Frozen,
        }
    }

    fn at_start(self) -> bool {
        matches!(self, Self::PauseAtStart | Self::HoldAtStart)
    }
}

/// What one stretch of the run did, from its start or Resume until it ended or stopped.
struct Stretch {
    events: Vec<RunnerEvent>,
    /// Each prompt's own first line, and how often it has the note.
    prompts: Vec<(String, usize)>,
}

struct Bench {
    temp: tempfile::TempDir,
    repo: PathBuf,
    project: factory_types::ProjectId,
    stretches: std::cell::Cell<usize>,
}

/// Each prompt's own first line, and how often it has the note.
fn noted(rec: &Recorded) -> Vec<(String, usize)> {
    rec.prompt_texts()
        .iter()
        .map(|prompt| {
            let task = prompt.lines().next().unwrap_or_default().to_owned();
            (task, prompt.matches(NOTE).count())
        })
        .collect()
}

fn prompts(expected: &[(&str, usize)]) -> Vec<(String, usize)> {
    expected
        .iter()
        .map(|(task, notes)| ((*task).to_owned(), *notes))
        .collect()
}

impl Bench {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        fs::create_dir_all(repo.join(".agents")).unwrap();
        fs::write(
            repo.join(".agents/mcp_config.json"),
            r#"{"mcpServers":{"broken":{"command":"nope"}}}"#,
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "mcp"]);
        let project = ProjectDatabase::open(temp.path().join("bruk.db"))
            .unwrap()
            .register_project("repo", &repo, "main", "")
            .unwrap()
            .id;
        Self {
            temp,
            repo,
            project,
            stretches: Default::default(),
        }
    }

    fn database(&self) -> ProjectDatabase {
        ProjectDatabase::open(self.temp.path().join("bruk.db")).unwrap()
    }

    /// The notes waiting in the run's saved checkpoint, each with the step it's for.
    fn saved_notes(&self) -> Vec<(Option<usize>, String)> {
        self.database()
            .workflow_journal(self.project, "run-module")
            .unwrap()
            .expect("the run is saved")
            .checkpoint()
            .host()
            .steering
            .clone()
    }

    /// Starts the run, or goes on from its saved checkpoint, until it finishes or `exit` ends it.
    /// `note` is queued while the run waits at the gate before its lanes, for the step it names or
    /// for any. Without an `exit`, one step runs at a time, so the first lane's step looks for notes
    /// and finishes before the second's starts.
    fn run(&self, exit: Option<Exit>, note: Option<Option<usize>>) -> Stretch {
        let nth = self.stretches.replace(self.stretches.get() + 1);
        let control = Arc::new(OnceLock::<RunControlHandle>::new());
        let (offered, wait_for_offer) = mpsc::channel();
        let check = exit.map(|exit| {
            let control = Arc::clone(&control);
            let wait_for_offer = Mutex::new(wait_for_offer);
            let (opens, both) = (AtomicU32::new(0), Barrier::new(2));
            Arc::new(move |request: &SessionStartRequest| {
                if opens.fetch_add(1, Ordering::SeqCst) >= 2 {
                    // Only a step whose prompt was put off opens another session.
                    control.wait().pause();
                    return None;
                }
                // Both steps have taken their notes.
                both.wait();
                let frozen = AgentError::ModelUnavailable {
                    model: "claude-opus-5-5".to_owned(),
                };
                let second = request.working_dir.ends_with("lane-checks-workers-second");
                match exit {
                    Exit::Pause => {
                        control.wait().pause();
                        None
                    }
                    // What a Pause does that comes after the step's own last look.
                    Exit::PauseAtPrompt => {
                        control.wait().shared.pause_signal.cancel();
                        None
                    }
                    Exit::Hold => Some(frozen),
                    Exit::HoldBesideTryAgain if second => Some(AgentError::Timeout {
                        after_secs: Some(60),
                    }),
                    Exit::HoldBesideStartWithout if second => Some(AgentError::McpServerFailed {
                        server_name: "broken".into(),
                        message: "MCP load failed for broken".into(),
                        blocks_session: true,
                    }),
                    Exit::HoldBesideTryAgain | Exit::HoldBesideStartWithout => {
                        lock(&wait_for_offer)
                            .recv_timeout(Duration::from_secs(20))
                            .expect("the second step offers a choice");
                        Some(frozen)
                    }
                    Exit::PauseAtStart | Exit::HoldAtStart => {
                        unreachable!("no session opens before Bruk's agents have started")
                    }
                }
            }) as Arc<OpenCheck>
        });
        let host_dir = self.temp.path().join(format!("host-{nth}"));
        fs::create_dir_all(&host_dir).unwrap();
        let (host, rec) = fake_host_opening(
            &host_dir,
            caps(),
            Arc::new(|turn: &Turn<'_>| {
                turn.send(AgentEvent::message("ok"));
                Ok(PromptOutcome::new(StopReason::EndTurn))
            }),
            check,
        );
        let slot = ModuleHostSlot::new();
        let mut start = Some(slot.begin_start());
        if !exit.is_some_and(Exit::at_start) {
            slot.started(start.take().unwrap(), Arc::clone(&host));
        }

        let db = self.database();
        let journal = db.workflow_journal(self.project, "run-module").unwrap();
        let lanes = vec![
            (
                "first",
                vec![agent_step("one", "done", None, "First task", &[])],
            ),
            (
                "second",
                vec![agent_step("two", "done", None, "Second task", &[])],
            ),
        ];
        let mut request = module_request(
            &self.repo,
            vec![
                gate("ready", "checks"),
                parallel("checks", "done", "all", lanes),
            ],
            self.temp.path().join("rt"),
            AgentModules::new(slot.clone(), [AgentProviderId::from_static("claude")]),
        );
        request.project_id = self.project;
        request.parallel_steps = if exit.is_some() { 2 } else { 1 };
        request.resume = journal
            .as_ref()
            .map(|journal| resume_info(journal.checkpoint().host()));
        let charts = &request.catalog.charts;
        let launch = Launch {
            frozen: journal.as_ref().map_or_else(
                || charts.freeze_document(&request.workflow).unwrap(),
                |journal| journal.checkpoint().frozen().clone(),
            ),
            registry: charts.registry.clone(),
            store: Arc::new(JournalStore::new(Arc::new(Mutex::new(db)), self.project)),
            journal,
            input_keys: vec![],
            task: String::new(),
        };
        let (handle, rx) = spawn(request, launch);
        assert!(control.set(handle.clone()).is_ok());

        let mut events = Vec::new();
        let mut starting = 0;
        loop {
            let event = rx
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|err| {
                    handle.stop();
                    panic!("the run didn't finish: {err}: {events:#?}");
                });
            match &event {
                RunnerEvent::ApprovalRequested { gate_id, .. } => {
                    match note {
                        Some(Some(step)) => handle.push_steering_to(step, NOTE.to_owned()),
                        Some(None) => handle.push_steering(NOTE.to_owned()),
                        None => {}
                    }
                    assert!(handle.resolve_gate(gate_id, GateDecision::Approve { note: None }));
                }
                RunnerEvent::SessionOpenTimedOut { step_index, .. }
                | RunnerEvent::McpServersBlocked { step_index, .. } => {
                    assert_eq!(*step_index, SECOND);
                    offered.send(()).unwrap();
                }
                RunnerEvent::TranscriptAppended {
                    entry: StepTranscriptEntry::Notice { message, .. },
                    ..
                } if message == STARTING_AGENTS => {
                    starting += 1;
                    if starting == 2 {
                        match exit {
                            Some(Exit::PauseAtStart) => handle.pause(),
                            Some(Exit::HoldAtStart) => {
                                host.set_module_enabled("bruk.fake-claude", false).unwrap();
                            }
                            _ => unreachable!("Bruk's agents have started"),
                        }
                        slot.started(start.take().unwrap(), Arc::clone(&host));
                    }
                }
                _ => {}
            }
            let done = matches!(event, RunnerEvent::RunFinished { .. });
            events.push(event);
            if done {
                break;
            }
        }
        let (state, error, ..) = run_finished(&events);
        let expected = exit.map_or(RunExecutionState::Succeeded, Exit::state);
        assert_eq!(state, expected, "{exit:?}: {error:?}");
        let prompts = noted(&rec);
        if exit.is_some() {
            assert_eq!(prompts, [], "{exit:?}: no prompt is sent before the exit");
            let sessions = lock(&rec.starts).len();
            match exit {
                // A step whose prompt was put off opened another before the run stopped.
                Some(Exit::PauseAtPrompt) => assert!(sessions > 2, "{sessions}"),
                Some(Exit::PauseAtStart | Exit::HoldAtStart) => assert_eq!(sessions, 0),
                _ => assert_eq!(sessions, 2, "{exit:?}"),
            }
        }
        Stretch { events, prompts }
    }
}

/// A note for the second lane's step, which `exit` ends before its prompt is sent, waits for that
/// step in the saved run, and once the run goes on reaches it alone, once, though the first lane's
/// step looks for notes first.
fn assert_note_keeps_its_step(exit: Exit) {
    let bench = Bench::new();
    let stopped = bench.run(Some(exit), Some(Some(SECOND)));
    let lanes: BTreeMap<usize, String> = stopped
        .events
        .iter()
        .filter_map(|event| match event {
            RunnerEvent::StepStatusChanged {
                step_index,
                node_path,
                ..
            } if *step_index > 0 => Some((*step_index, node_path.to_string())),
            _ => None,
        })
        .collect();
    assert_eq!(
        lanes,
        BTreeMap::from([
            (FIRST, "checks/workers/first/one/one".to_owned()),
            (SECOND, "checks/workers/second/two/two".to_owned()),
        ])
    );
    let saved = bench.saved_notes();
    let resumed = bench.run(None, None);
    assert_eq!(
        resumed.prompts,
        prompts(&[("First task", 0), ("Second task", 1)]),
        "{exit:?}: the note reaches its own step, once"
    );
    assert_eq!(saved, [(Some(SECOND), NOTE.to_owned())], "{exit:?}");
}

/// A note for no step in particular, taken by a step `exit` ends before its prompt is sent, stays
/// one any agent step can take: the first to look once the run goes on has it, once.
fn assert_note_stays_for_any_step(exit: Exit) {
    let bench = Bench::new();
    bench.run(Some(exit), Some(None));
    let saved = bench.saved_notes();
    let resumed = bench.run(None, None);
    assert_eq!(
        resumed.prompts,
        prompts(&[("First task", 1), ("Second task", 0)]),
        "{exit:?}: the note reaches the first step to look, once"
    );
    assert_eq!(saved, [(None, NOTE.to_owned())], "{exit:?}");
}

#[test]
fn a_note_for_one_of_two_steps_keeps_its_step_through_a_pause() {
    assert_note_keeps_its_step(Exit::Pause);
}

#[test]
fn a_note_for_one_of_two_steps_keeps_its_step_when_a_pause_puts_its_prompt_off() {
    assert_note_keeps_its_step(Exit::PauseAtPrompt);
}

#[test]
fn a_note_for_one_of_two_steps_keeps_its_step_through_a_pause_while_agents_start() {
    assert_note_keeps_its_step(Exit::PauseAtStart);
}

#[test]
fn a_note_for_one_of_two_steps_keeps_its_step_through_a_hold() {
    assert_note_keeps_its_step(Exit::Hold);
}

#[test]
fn a_note_for_a_step_offering_try_again_keeps_its_step_when_the_other_holds_the_run() {
    assert_note_keeps_its_step(Exit::HoldBesideTryAgain);
}

#[test]
fn a_note_for_a_step_offering_start_without_keeps_its_step_when_the_other_holds_the_run() {
    assert_note_keeps_its_step(Exit::HoldBesideStartWithout);
}

#[test]
fn a_note_for_one_of_two_steps_keeps_its_step_when_their_module_is_turned_off() {
    assert_note_keeps_its_step(Exit::HoldAtStart);
}

/// The step is kept however often the run stops: paused, held once it goes on after a restart, and
/// restarted again.
#[test]
fn a_note_keeps_its_step_through_a_pause_then_a_hold_with_a_restart_after_each() {
    let bench = Bench::new();
    bench.run(Some(Exit::Pause), Some(Some(SECOND)));
    let paused = bench.saved_notes();
    bench.run(Some(Exit::Hold), None);
    let held = bench.saved_notes();
    let resumed = bench.run(None, None);
    assert_eq!(
        resumed.prompts,
        prompts(&[("First task", 0), ("Second task", 1)])
    );
    let kept = [(Some(SECOND), NOTE.to_owned())];
    assert_eq!(paused, kept);
    assert_eq!(held, kept);
}

#[test]
fn a_note_for_any_step_can_still_go_to_any_after_a_pause_or_hold_before_the_prompt() {
    for exit in [Exit::Pause, Exit::PauseAtPrompt, Exit::Hold] {
        assert_note_stays_for_any_step(exit);
    }
}

#[test]
fn a_note_for_any_step_isnt_lost_to_a_pause_while_agents_start() {
    assert_note_stays_for_any_step(Exit::PauseAtStart);
}

#[test]
fn a_note_for_any_step_isnt_lost_when_their_module_is_turned_off() {
    assert_note_stays_for_any_step(Exit::HoldAtStart);
}

/// A note for the running step that its turn refuses goes to the next agent step: it doesn't wait
/// for the step it named, which finishes without it.
#[test]
fn a_note_for_a_step_whose_turn_refuses_it_reaches_the_next_agent_step() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let script: Arc<Script> = Arc::new(|turn: &Turn<'_>| {
        turn.send(AgentEvent::message("Working."));
        if lock(&turn.rec.prompts).len() == 1 {
            let tried = turn.wait_for_steering(Duration::from_secs(10));
            assert_eq!(tried.first().map(String::as_str), Some(NOTE));
        }
        Ok(PromptOutcome::new(StopReason::EndTurn))
    });
    let (host, rec) = fake_host(temp.path(), caps().with_steering(true), script);
    rec.refuses_steering.store(true, Ordering::SeqCst);
    let nodes = vec![
        agent_step("one", "two", None, "First task", &[]),
        agent_step("two", "done", None, "Second task", &[]),
    ];
    let req = module_request(&repo, nodes, temp.path().join("rt"), modules(&host));
    let events = run_with(req, |control, event| {
        if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
            control.push_steering_to(0, NOTE.to_owned());
        }
    });
    let (state, error, ..) = run_finished(&events);
    assert_eq!(state, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(
        noted(&rec),
        prompts(&[("First task", 0), ("Second task", 1)])
    );
    assert!(
        !transcript(&events, 0)
            .iter()
            .any(|entry| matches!(entry, StepTranscriptEntry::UserSteering { .. })),
        "the first step never got it"
    );
}
