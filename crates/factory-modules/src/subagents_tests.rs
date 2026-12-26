//! The subagent supervisor (BRUK-111) with a fake agent in a real module host: its start and wait
//! tools, queueing past the limit, reports, cancelled waits and Stop, and how children's models and
//! limits are chosen. The runner's and the chat's tests drive it end to end through each agent's
//! ACP adapter.

use std::{
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use factory_module_api::{
    AgentProviderId, CancelToken, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    agent::{
        AgentCapabilities, AgentDescriptor, AgentError, AgentEvent, AgentProvider, AgentSession,
        AgentSessionCallbacks, AgentStatus, AuthStatus, InstallStatus, PromptContent,
        PromptOutcome, PromptRequest, SandboxMode, SessionStartRequest, StopReason, UsageReport,
        UsageScope,
    },
};
use serde_json::{Value, json};

use factory_types::{SubagentStatus, SubagentWait};

use crate::{
    BrukTool, BrukToolCall, BrukTools, ChildChange, ChildModels, ChildOutcome, ChildSignedOut,
    ModelPick, ModuleHost, ModuleHostConfig, SessionRequest, SubagentChild, SubagentDef,
    SubagentLauncher, SubagentSettings, Subagents, lock,
    subagents::{WAIT_TOOL, excerpt, quiet_cause, signed_out_cause},
};

/// How long a test waits for what it's sure comes before it fails.
const SURE: Duration = Duration::from_secs(10);

/// What the fake agent's sessions were asked, and what lets a waiting turn end.
#[derive(Default)]
struct Seen {
    starts: Mutex<Vec<SessionStartRequest>>,
    cancels: Mutex<u32>,
    closes: Mutex<u32>,
    release: AtomicBool,
    /// Sessions don't open: the agent is signed out.
    signed_out_opens: AtomicBool,
    /// The models no session can be put on.
    unavailable: Mutex<Vec<String>>,
    /// Lets a `sign out later` turn find the agent signed out.
    sign_out: AtomicBool,
    /// A `stuck` turn is running, and has reported what it used so far unless it's stuck quietly.
    reported: AtomicBool,
    /// A `stuck` turn has ended.
    unstuck: AtomicBool,
    /// A `hold` turn is running.
    holding: AtomicBool,
    /// Woken, with it locked, by each change above, and by a turn's cancel.
    changes: Mutex<()>,
    changed: Condvar,
}

impl Seen {
    /// Wakes whatever waits for a change.
    fn wake(&self) {
        let _changes = lock(&self.changes);
        self.changed.notify_all();
    }

    /// Raises `flag`, one of its own, and wakes whatever waits for it.
    fn set(&self, flag: &AtomicBool) {
        flag.store(true, Ordering::SeqCst);
        self.wake();
    }

    /// Waits up to `limit` until `done` says so, looking again at each change, and says whether it
    /// did.
    fn wait_until(&self, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let changes = lock(&self.changes);
        let (_changes, _) = self
            .changed
            .wait_timeout_while(changes, limit, |_| !done())
            .unwrap_or_else(PoisonError::into_inner);
        done()
    }
}

struct Agent(Arc<Seen>);

impl AgentProvider for Agent {
    fn descriptor(&self) -> AgentDescriptor {
        AgentDescriptor::new(AgentProviderId::from_static("fake"), "Fake", "Fk").with_capabilities(
            AgentCapabilities::new()
                .with_cancel(true)
                .with_mcp_stdio(true),
        )
    }

    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        Ok(AgentStatus::new(
            InstallStatus::installed("1.0"),
            AuthStatus::signed_in(),
        ))
    }

    fn open_session(
        &self,
        _ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        _cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        let model = request.model.clone().unwrap_or_default();
        lock(&self.0.starts).push(request);
        self.0.wake();
        if lock(&self.0.unavailable).contains(&model) {
            return Err(AgentError::ModelUnavailable { model });
        }
        if self.0.signed_out_opens.load(Ordering::SeqCst) {
            return Err(AgentError::AuthRequired {
                message: "Not logged in".into(),
            });
        }
        Ok(Arc::new(Session {
            seen: Arc::clone(&self.0),
            cancelled: CancelToken::new(),
            callbacks,
        }))
    }
}

/// A turn does what its task says: `hold` waits to be released or stopped, `stuck` reports what
/// it used so far and waits to be released whatever happens (`stuck quietly` the same without
/// reporting anything, as real agents, which report a turn's usage only when it ends), `fail` fails, `refuse` refuses,
/// `sign out later` finds the agent signed out once told to, and anything else is answered
/// `done: <task>` at a cost of 1¢.
struct Session {
    seen: Arc<Seen>,
    cancelled: CancelToken,
    callbacks: Arc<dyn AgentSessionCallbacks>,
}

impl AgentSession for Session {
    fn session_id(&self) -> &str {
        "fake"
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        let task: String = request
            .content
            .iter()
            .filter_map(|part| match part {
                PromptContent::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let mut usage = UsageReport::new(UsageScope::Turn);
        usage.input_tokens = 100;
        usage.output_tokens = 10;
        usage.cost_micros = Some(10_000);
        let released = || self.seen.release.load(Ordering::SeqCst);
        match task.as_str() {
            "hold" => {
                let _woken = {
                    let seen = Arc::clone(&self.seen);
                    cancel.on_cancel(move || seen.wake())
                };
                let cancelled = || cancel.is_cancelled() || self.cancelled.is_cancelled();
                self.seen.set(&self.seen.holding);
                self.seen
                    .wait_until(Duration::from_secs(20), || released() || cancelled());
                if !released() && cancelled() {
                    return Ok(PromptOutcome::new(StopReason::Cancelled).with_usage(usage));
                }
                Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
            }
            "stuck" | "stuck quietly" => {
                if task == "stuck" {
                    self.callbacks.on_event(AgentEvent::Usage(usage.clone()));
                }
                self.seen.set(&self.seen.reported);
                self.seen.wait_until(Duration::from_secs(20), released);
                self.seen.set(&self.seen.unstuck);
                Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
            }
            "fail" => Err(AgentError::other("the model went away")),
            "sign out later" => {
                self.seen.wait_until(Duration::from_secs(20), || {
                    self.seen.sign_out.load(Ordering::SeqCst)
                });
                Err(AgentError::AuthRequired {
                    message: "Authentication required".into(),
                })
            }
            "refuse" => Ok(PromptOutcome::new(StopReason::Refusal)),
            _ => Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage)),
        }
    }

    fn cancel(&self) -> Result<(), AgentError> {
        *lock(&self.seen.cancels) += 1;
        self.cancelled.cancel();
        self.seen.wake();
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        *lock(&self.seen.closes) += 1;
        self.seen.wake();
        Ok(())
    }
}

struct FakeModule(Arc<Seen>);

impl Module for FakeModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.fake"), "Fake", "1.0.0")
            .with_agent_provider(AgentProviderId::from_static("fake"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(Agent(Arc::clone(&self.0)))]
    }
}

/// Children's sessions in `dir`, each given Bruk's tools (which the supervisor takes out), and
/// what happened to them and to the waits for them.
struct Launcher {
    dir: std::path::PathBuf,
    changes: Mutex<Vec<String>>,
    waits: Mutex<Vec<SubagentWait>>,
}

impl SubagentLauncher for Launcher {
    fn session_request(&self, child: &SubagentChild) -> Result<SessionRequest, String> {
        if child.task == "unstartable" {
            return Err("its MCP server isn't set up".to_owned());
        }
        let tools = BrukTools::new(Arc::new(|_: &BrukToolCall, _: &CancelToken| {
            Ok(String::new())
        }))
        .with_tool(BrukTool::new("nested", "A tool a child mustn't have."));
        Ok(SessionRequest::new(
            AgentProviderId::from_static("fake"),
            &self.dir,
            SandboxMode::WorkspaceWrite,
        )
        .with_model(child.subagent.id.clone())
        .with_bruk_tools(tools))
    }

    fn on_parents_model(
        &self,
        _child: &SubagentChild,
        request: SessionRequest,
    ) -> Option<SessionRequest> {
        Some(request.with_model("parents"))
    }

    fn on_event(&self, _child: &SubagentChild, _event: AgentEvent) {}

    fn on_change(&self, child: &SubagentChild, change: ChildChange<'_>) {
        let change = match change {
            ChildChange::Delegated { queued: false, .. } => "delegated".to_owned(),
            ChildChange::Delegated {
                queued: true,
                running,
            } => format!("queued after {running}"),
            ChildChange::Started => "started".to_owned(),
            ChildChange::Finished(report) => {
                let ran = if report.duration.is_some() {
                    ""
                } else {
                    " (never ran)"
                };
                format!("{}{ran}", report.outcome.label())
            }
        };
        lock(&self.changes).push(format!("{} {change}", child.id));
    }

    fn on_wait(&self, wait: &SubagentWait) {
        lock(&self.waits).push(wait.clone());
    }

    fn on_signed_out(&self, found: &ChildSignedOut) {
        lock(&self.changes).push(format!("{} found the agent signed out", found.child));
    }
}

struct Fixture {
    telemetry: crate::telemetry::Telemetry,
    _dir: tempfile::TempDir,
    seen: Arc<Seen>,
    launcher: Arc<Launcher>,
    subagents: Subagents,
    tools: BrukTools,
}

fn fixture(limit: u32, wait: Duration) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let seen = Arc::new(Seen::default());
    let host = ModuleHost::start(
        ModuleHostConfig::new(dir.path().join("modules")),
        vec![Arc::new(FakeModule(Arc::clone(&seen)))],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());
    let launcher = Arc::new(Launcher {
        dir: dir.path().to_path_buf(),
        changes: Mutex::default(),
        waits: Mutex::default(),
    });
    let telemetry = host.telemetry.clone();
    let subagents = Subagents::new(
        Arc::new(host),
        [
            SubagentDef::new("reviewer", "Reviewer", "Reviews changes for bugs."),
            SubagentDef::new("test-writer", "Test writer", "Writes tests."),
        ],
        limit,
        Arc::clone(&launcher) as Arc<dyn SubagentLauncher>,
    )
    .with_wait_limit(wait);
    let tools = subagents.bruk_tools();
    Fixture {
        telemetry,
        _dir: dir,
        seen,
        launcher,
        subagents,
        tools,
    }
}

impl Fixture {
    fn call(&self, tool: &str, arguments: Value) -> Result<String, String> {
        self.call_with(tool, arguments, &CancelToken::new())
    }

    fn call_with(
        &self,
        tool: &str,
        arguments: Value,
        cancel: &CancelToken,
    ) -> Result<String, String> {
        let call = BrukToolCall {
            tool: tool.to_owned(),
            arguments,
        };
        self.tools.handler.call(&call, cancel)
    }

    fn start(&self, tool: &str, task: &str) -> String {
        let answer = self.call(tool, json!({ "task": task })).unwrap();
        // "Started Reviewer as `reviewer-1`." or "Queued …".
        answer.split('`').nth(1).unwrap().to_owned()
    }

    fn wait(&self, ids: &[&str]) -> String {
        self.call(WAIT_TOOL, json!({ "ids": ids })).unwrap()
    }

    fn changes(&self) -> Vec<String> {
        lock(&self.launcher.changes).clone()
    }

    /// Each wait as it returned: the ids it reported and how each ended, then the ids still to
    /// come and how each stood.
    fn waits(&self) -> Vec<(Vec<String>, Vec<String>)> {
        let line = |child: &factory_types::SubagentRef| {
            format!("{} {}", child.child_id, child.status.label())
        };
        lock(&self.launcher.waits)
            .iter()
            .map(|wait| {
                (
                    wait.reported.iter().map(line).collect(),
                    wait.still_running.iter().map(line).collect(),
                )
            })
            .collect()
    }
}

#[test]
fn each_subagent_gets_a_start_tool_described_by_it_and_all_share_the_wait_tool() {
    let f = fixture(4, Duration::from_secs(5));
    let names: Vec<&str> = f
        .tools
        .tools()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    // `-` isn't kept: Codex changes it in tool names.
    assert_eq!(
        names,
        [
            "delegate_to_reviewer",
            "delegate_to_test_writer",
            "wait_for_subagents"
        ]
    );
    let reviewer = &f.tools.tools()[0];
    assert!(
        reviewer
            .description
            .starts_with("Reviews changes for bugs.")
    );
    assert_eq!(reviewer.input_schema["required"], json!(["task"]));
    assert_eq!(f.tools.tools()[2].input_schema["required"], json!(["ids"]));
    let instructions = f.tools.instructions.as_deref().unwrap();
    assert!(instructions.contains("delegate_to_reviewer: Reviewer. Reviews changes for bugs."));
    assert!(instructions.contains("up to 4 run at once"));

    // Ids that come out the same, or too long for Claude, still make tools of their own.
    let named = crate::subagents::start_tool_names(vec![
        SubagentDef::new("a-b", "One", "1"),
        SubagentDef::new("a_b", "Two", "2"),
        SubagentDef::new("a-b", "Again", "listed twice"),
        SubagentDef::new("x".repeat(80), "Long", "3"),
    ]);
    let names: Vec<&str> = named.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names[..2], ["delegate_to_a_b", "delegate_to_a_b_2"]);
    assert_eq!(names.len(), 3);
    assert_eq!(names[2].len(), 64 - "mcp__bruk__".len());
}

#[test]
fn a_start_returns_the_childs_id_at_once_and_a_wait_returns_its_report() {
    let f = fixture(4, Duration::from_secs(10));
    let id = f.start("delegate_to_reviewer", "look at main.rs");
    assert_eq!(id, "reviewer-1");
    let answer = f.wait(&[&id]);
    assert!(
        answer.contains("## Report from `reviewer-1` (Reviewer, finished)"),
        "{answer}"
    );
    assert!(
        answer.contains("Every subagent you asked about has reported."),
        "{answer}"
    );
    let finished = f.subagents.finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1.outcome, ChildOutcome::Finished);
    assert_eq!(
        finished[0].1.usage.as_ref().unwrap().cost_micros,
        Some(10_000)
    );
    assert_eq!(
        f.changes(),
        [
            "reviewer-1 delegated",
            "reviewer-1 started",
            "reviewer-1 finished"
        ]
    );
    assert!(finished[0].1.duration.is_some(), "it says how long it ran");
    // Asked again, it gives the report again rather than nothing.
    assert!(f.wait(&[&id]).contains("Report from `reviewer-1`"));
    // An empty task is turned away.
    assert!(
        f.call("delegate_to_reviewer", json!({ "task": " " }))
            .is_err()
    );
}

#[test]
fn a_wait_returns_when_another_child_finishes_or_at_its_limit_with_the_ids_still_running() {
    // Waits that don't wait at all: each returns what has come by then.
    let f = fixture(4, Duration::ZERO);
    let held = f.start("delegate_to_reviewer", "hold");
    let quick = f.start("delegate_to_test_writer", "quick");
    assert!(f.subagents.wait_for_finished(1, SURE));
    let answer = f.wait(&[&held, &quick]);
    assert!(answer.contains("Report from `test-writer-1`"), "{answer}");
    assert!(answer.contains("Still running: `reviewer-1`"), "{answer}");
    assert!(answer.contains("Call wait_for_subagents again"), "{answer}");
    // Nothing more comes within the wait's limit.
    let answer = f.wait(&[&held]);
    assert!(!answer.contains("Report from"), "{answer}");
    assert!(answer.contains("Still running: `reviewer-1`"), "{answer}");
    f.seen.set(&f.seen.release);
    assert!(f.subagents.wait_for_finished(2, SURE));
    assert!(
        f.wait(&[&held])
            .contains("Report from `reviewer-1` (Reviewer, finished)")
    );
    // Each wait says what it returned, for people.
    let report = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        f.waits(),
        [
            (
                report(&["test-writer-1 finished"]),
                report(&["reviewer-1 running"])
            ),
            (report(&[]), report(&["reviewer-1 running"])),
            (report(&["reviewer-1 finished"]), report(&[])),
        ]
    );
    // No ids at all: whatever is still to come, which is nothing now.
    assert!(
        f.call(WAIT_TOOL, json!({}))
            .unwrap()
            .contains("nothing to wait for")
    );
}

#[test]
fn pause_releases_a_queued_wait_and_drains_the_running_child_once() {
    let f = fixture(1, SURE);
    let pause = CancelToken::new();
    let _watch = f.subagents.on_pause(&pause);
    let first = f.start("delegate_to_reviewer", "hold");
    assert!(
        f.seen
            .wait_until(SURE, || f.seen.holding.load(Ordering::SeqCst))
    );
    let queued = f.start("delegate_to_reviewer", "hold");
    std::thread::scope(|scope| {
        let wait = scope.spawn(|| f.wait(&[&queued]));
        assert!(f.subagents.wait_for_a_waiting_call(SURE));
        pause.cancel();
        assert!(wait.join().unwrap().contains("did not start"));
        assert!(
            f.call("delegate_to_reviewer", json!({"task":"late"}))
                .is_err()
        );
        assert_eq!(f.subagents.running()[0].id, first);
        f.seen.set(&f.seen.release);
        f.subagents.drain_on_pause(&CancelToken::new());
    });
    f.subagents.join_children();
    assert_eq!(lock(&f.seen.starts).len(), 1);
    assert_eq!(f.subagents.finished().len(), 2);
    assert!(f.subagents.running().is_empty());
}

#[test]
fn starts_beyond_the_limit_are_queued_and_listed_as_still_running() {
    let f = fixture(1, Duration::ZERO);
    assert!(!f.tools.handler.work_running(), "nothing started yet");
    let first = f.start("delegate_to_reviewer", "hold");
    let answer = f
        .call("delegate_to_reviewer", json!({ "task": "hold" }))
        .unwrap();
    assert!(
        answer.starts_with("Queued Reviewer as `reviewer-2`"),
        "{answer}"
    );
    let answer = f.wait(&[&first, "reviewer-2"]);
    assert!(
        answer.contains("Still running: `reviewer-1`, `reviewer-2` (`reviewer-2` queued"),
        "{answer}"
    );
    assert!(f.seen.wait_until(SURE, || !lock(&f.seen.starts).is_empty()));
    assert_eq!(lock(&f.seen.starts).len(), 1, "only one runs at once");
    // Only the one that runs counts as running, for naming those that went quiet (BRUK-123).
    let running: Vec<String> = f
        .subagents
        .running()
        .iter()
        .map(SubagentChild::label)
        .collect();
    assert_eq!(running, ["Reviewer (reviewer-1)"]);
    // While children haven't ended, only the parent's own tool calls are work (BRUK-152).
    assert!(f.tools.handler.work_running());
    f.seen.set(&f.seen.release);
    assert!(f.subagents.wait_for_finished(2, SURE));
    assert!(f.subagents.running().is_empty());
    assert!(!f.tools.handler.work_running());
    // The first starts on a thread of its own, so it may say so after the second is queued.
    let mut changes = f.changes();
    changes[1..3].sort();
    assert_eq!(
        changes,
        [
            "reviewer-1 delegated",
            "reviewer-1 started",
            "reviewer-2 queued after 1",
            "reviewer-1 finished",
            "reviewer-2 started",
            "reviewer-2 finished",
        ]
    );
    // The wait said which was queued.
    let waits = lock(&f.launcher.waits).clone();
    let still: Vec<(&str, SubagentStatus)> = waits[0]
        .still_running
        .iter()
        .map(|child| (child.child_id.as_str(), child.status))
        .collect();
    assert_eq!(
        still,
        [
            ("reviewer-1", SubagentStatus::Running),
            ("reviewer-2", SubagentStatus::Queued)
        ]
    );
}

#[test]
fn a_cancelled_wait_doesnt_stop_the_children_and_their_reports_wait_for_the_next() {
    let f = fixture(4, Duration::from_secs(10));
    let id = f.start("delegate_to_reviewer", "hold");
    let cancel = CancelToken::new();
    // Cancelled once it waits, well within its limit.
    let cancelling = std::thread::scope(|scope| {
        let cancelling = scope.spawn(|| {
            assert!(f.subagents.wait_for_a_waiting_call(SURE));
            cancel.cancel();
        });
        assert_eq!(
            f.call_with(WAIT_TOOL, json!({ "ids": [&id] }), &cancel)
                .unwrap(),
            ""
        );
        cancelling.join()
    });
    cancelling.unwrap();
    assert_eq!(*lock(&f.seen.cancels), 0, "the child kept working");
    f.seen.set(&f.seen.release);
    assert!(
        f.wait(&[&id])
            .contains("Report from `reviewer-1` (Reviewer, finished)")
    );
}

#[test]
fn failures_refusals_and_children_that_cant_start_report_why() {
    let f = fixture(4, Duration::from_secs(10));
    let failed = f.start("delegate_to_reviewer", "fail");
    let refused = f.start("delegate_to_reviewer", "refuse");
    let unstartable = f.start("delegate_to_reviewer", "unstartable");
    let answer = f.wait(&[&failed, &refused, &unstartable]);
    let answer = if answer.contains("Still running") {
        format!("{answer}\n{}", f.wait(&[&failed, &refused, &unstartable]))
    } else {
        answer
    };
    let answer = if answer.contains("Still running") {
        format!("{answer}\n{}", f.wait(&[&failed, &refused, &unstartable]))
    } else {
        answer
    };
    assert!(
        answer.contains("(Reviewer, failed)\n\nReviewer failed: "),
        "{answer}"
    );
    assert!(answer.contains("the model went away"), "{answer}");
    assert!(
        answer.contains("(Reviewer, refused)\n\nReviewer refused to carry on with the task."),
        "{answer}"
    );
    assert!(
        answer.contains("Reviewer couldn't start: its MCP server isn't set up"),
        "{answer}"
    );
    assert!(
        f.wait(&["nobody-1"])
            .contains("No subagent has the id `nobody-1`.")
    );
    // None of them found the agent signed out.
    assert_eq!(f.subagents.signed_out(), None);
}

/// A child whose turn finds the agent signed out (BRUK-126) hands its parent no report it might
/// work around: a wait already under way returns at once saying that Bruk is ending the parent's
/// turn, and so do the waits and starts after it. Nothing more starts, not even a queued child,
/// and the parent's side learns what it found, to stop the rest and hold the work.
#[test]
fn a_child_that_finds_its_agent_signed_out_ends_its_parents_work_without_a_report() {
    let f = fixture(2, Duration::from_secs(10));
    let held = f.start("delegate_to_reviewer", "hold");
    let signing_out = f.start("delegate_to_test_writer", "sign out later");
    let queued = f.start("delegate_to_reviewer", "quick");
    assert!(f.seen.wait_until(SURE, || lock(&f.seen.starts).len() == 2));
    assert_eq!(f.subagents.signed_out(), None);
    // The agent is found signed out once the wait waits, well within its limit.
    let (answer, signing) = std::thread::scope(|scope| {
        let signing = scope.spawn(|| {
            assert!(f.subagents.wait_for_a_waiting_call(SURE));
            f.seen.set(&f.seen.sign_out);
        });
        let answer = f.wait(&[&held, &signing_out, &queued]);
        (answer, signing.join())
    });
    signing.unwrap();
    assert!(
        answer.starts_with(
            "Bruk is ending this turn: subagent Test writer (test-writer-1) found the agent signed out"
        ),
        "{answer}"
    );
    assert!(!answer.contains("Report from"), "{answer}");
    assert_eq!(
        f.subagents.signed_out(),
        Some(ChildSignedOut {
            child: "Test writer (test-writer-1)".to_owned(),
            message: "Authentication required".to_owned(),
        })
    );
    // Nothing was handed over, so the wait isn't said; the next one says the same.
    assert!(f.waits().is_empty());
    assert_eq!(f.wait(&[&held]), answer);
    let refused = f
        .call("delegate_to_reviewer", json!({ "task": "more" }))
        .unwrap_err();
    assert_eq!(refused, answer);
    // The queued child never starts, even once the one that found it has ended.
    assert!(f.subagents.wait_for_finished(1, SURE));
    assert_eq!(lock(&f.seen.starts).len(), 2);
    let running: Vec<String> = f
        .subagents
        .running()
        .iter()
        .map(SubagentChild::label)
        .collect();
    assert_eq!(running, ["Reviewer (reviewer-1)"]);
    // The parent's side stops the rest.
    f.subagents.close(SURE);
    assert_eq!(lock(&f.seen.starts).len(), 2);
    let changes = f.changes();
    // The parent's side heard of it once, before the child that found it ended.
    let found = changes
        .iter()
        .position(|change| change == "Test writer (test-writer-1) found the agent signed out")
        .unwrap_or_else(|| panic!("{changes:?}"));
    let failed = changes
        .iter()
        .position(|change| change == "test-writer-1 failed")
        .unwrap_or_else(|| panic!("{changes:?}"));
    assert!(found < failed, "{changes:?}");
    assert_eq!(
        changes
            .iter()
            .filter(|change| change.ends_with("found the agent signed out"))
            .count(),
        1,
        "{changes:?}"
    );
    assert!(
        changes.contains(&"reviewer-1 stopped".to_owned()),
        "{changes:?}"
    );
    assert!(
        changes.contains(&"reviewer-2 stopped (never ran)".to_owned()),
        "{changes:?}"
    );
}

/// A child whose session won't open because the agent is signed out counts the same way
/// (BRUK-126).
#[test]
fn a_child_whose_session_wont_open_for_a_sign_in_ends_its_parents_work_too() {
    let f = fixture(4, Duration::from_secs(10));
    f.seen.signed_out_opens.store(true, Ordering::SeqCst);
    let id = f.start("delegate_to_reviewer", "quick");
    let answer = f.wait(&[&id]);
    assert!(
        answer.starts_with(
            "Bruk is ending this turn: subagent Reviewer (reviewer-1) found the agent signed out"
        ),
        "{answer}"
    );
    assert_eq!(
        f.subagents.signed_out(),
        Some(ChildSignedOut {
            child: "Reviewer (reviewer-1)".to_owned(),
            message: "Not logged in".to_owned(),
        })
    );
    assert!(f.subagents.wait_for_finished(1, SURE));
    let finished = f.subagents.finished();
    assert_eq!(finished[0].1.outcome, ChildOutcome::Failed);
    assert_eq!(finished[0].1.text, "Reviewer couldn't start: Not logged in");
    assert_eq!(
        f.changes(),
        [
            "reviewer-1 delegated",
            "reviewer-1 started",
            "Reviewer (reviewer-1) found the agent signed out",
            "reviewer-1 failed",
        ]
    );
}

/// A child whose session can't be put on its model version opens another on its parent's model,
/// once: when that one isn't available either, the child fails, saying why (BRUK-909).
#[test]
fn a_child_whose_model_version_isnt_available_runs_on_its_parents_model() {
    for (unavailable, outcome) in [
        (&["reviewer"][..], ChildOutcome::Finished),
        (&["reviewer", "parents"][..], ChildOutcome::Failed),
    ] {
        let f = fixture(4, Duration::from_secs(10));
        *lock(&f.seen.unavailable) = unavailable.iter().map(|&m| m.to_owned()).collect();
        let id = f.start("delegate_to_reviewer", "quick");
        f.wait(&[&id]);
        assert!(f.subagents.wait_for_finished(1, SURE));
        let report = &f.subagents.finished()[0].1;
        assert_eq!(report.outcome, outcome, "{}", report.text);
        if outcome == ChildOutcome::Failed {
            assert_eq!(
                report.text,
                "Reviewer couldn't start: the session couldn't be put on the model parents"
            );
        }
        let asked: Vec<_> = lock(&f.seen.starts)
            .iter()
            .map(|start| start.model.clone().unwrap())
            .collect();
        assert_eq!(asked, ["reviewer", "parents"]);
    }
}

/// A step or reply that stops for a sign-in says whose agent it is, and which of its subagents
/// found it, when one did (BRUK-126).
#[test]
fn a_sign_out_names_the_subagent_that_found_it() {
    assert_eq!(signed_out_cause("Claude", None), "Claude isn't signed in");
    assert_eq!(
        signed_out_cause("Codex", Some("Reviewer (reviewer-1)")),
        "Codex isn't signed in, as its subagent Reviewer (reviewer-1) found"
    );
}

#[test]
fn children_never_get_bruks_tools() {
    // The host has no relay, so a child given Bruk's tools wouldn't even open.
    let f = fixture(4, Duration::from_secs(10));
    let id = f.start("delegate_to_reviewer", "quick");
    assert!(f.wait(&[&id]).contains("(Reviewer, finished)"));
    let starts = lock(&f.seen.starts);
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].bruk_mcp_server, None);
}

#[test]
fn stop_ends_running_and_queued_children_and_nothing_more_starts() {
    let f = fixture(1, Duration::from_secs(10));
    let running = f.start("delegate_to_reviewer", "hold");
    let queued = f.start("delegate_to_test_writer", "hold");
    // Stop finds its turn running.
    assert!(
        f.seen
            .wait_until(SURE, || f.seen.holding.load(Ordering::SeqCst))
    );
    f.subagents.stop(Duration::from_secs(5));
    // The queued one reports at once, the running one once its turn has stopped.
    let mut answer = f.wait(&[&running, &queued]);
    if answer.contains("Still running") {
        answer.push_str(&f.wait(&[&running]));
    }
    assert!(answer.contains("(Reviewer, stopped)"), "{answer}");
    assert!(
        answer.contains("(Test writer, stopped)\n\nTest writer was stopped before it started."),
        "{answer}"
    );
    assert!(*lock(&f.seen.cancels) >= 1);
    assert_eq!(
        lock(&f.seen.starts).len(),
        1,
        "the queued one never started"
    );
    assert!(
        f.changes()
            .contains(&"test-writer-1 stopped (never ran)".to_owned())
    );
    assert!(
        f.call("delegate_to_reviewer", json!({ "task": "more" }))
            .is_err()
    );
    // Its stopped turn's usage still counts.
    let usage: u64 = f
        .subagents
        .finished()
        .iter()
        .filter_map(|(_, report)| report.usage.as_ref())
        .map(UsageReport::total_tokens)
        .sum();
    assert_eq!(usage, 110);
}

#[test]
fn closing_after_the_parents_turn_stops_the_children_nobody_waited_for() {
    let f = fixture(4, Duration::from_secs(10));
    f.start("delegate_to_reviewer", "hold");
    assert!(
        f.seen
            .wait_until(SURE, || f.seen.holding.load(Ordering::SeqCst))
    );
    // Its turn ends on the cancel, well within the grace.
    f.subagents.close(SURE);
    let finished = f.subagents.finished();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1.outcome, ChildOutcome::Stopped);
    assert!(*lock(&f.seen.closes) >= 1, "its session was closed");
}

#[test]
fn a_child_that_doesnt_end_once_its_session_is_closed_is_stopped_and_what_it_used_counts() {
    let f = fixture(4, Duration::from_secs(10));
    let id = f.start("delegate_to_reviewer", "stuck");
    assert!(
        f.seen
            .wait_until(SURE, || f.seen.reported.load(Ordering::SeqCst))
    );
    // Twice the grace for it to end, the grace again once its session is closed, then given up:
    // at once, without a grace.
    f.subagents.close(Duration::ZERO);
    assert!(*lock(&f.seen.closes) >= 1, "its session was closed");
    assert!(!f.seen.unstuck.load(Ordering::SeqCst));
    assert!(f.subagents.running().is_empty());
    // Given up on, it no longer keeps its parent's messages from counting (BRUK-152).
    assert!(!f.tools.handler.work_running());
    let finished = f.subagents.finished();
    let [(child, report)] = finished.as_slice() else {
        panic!("{finished:?}");
    };
    assert_eq!(child.id, id);
    assert_eq!(report.outcome, ChildOutcome::Stopped);
    assert_eq!(report.text, "Reviewer was stopped before it finished.");
    // What it had reported using counts.
    assert_eq!(
        report.usage.as_ref().map(UsageReport::total_tokens),
        Some(110)
    );
    assert!(!report.tokens_unreported);
    assert!(report.duration.is_some());
    let said = [
        format!("{id} delegated"),
        format!("{id} started"),
        format!("{id} stopped"),
    ];
    assert_eq!(f.changes(), said);

    // Its turn ending after all changes nothing: it stays stopped, said once and counted once.
    f.seen.set(&f.seen.release);
    f.subagents.join_children();
    assert!(f.seen.unstuck.load(Ordering::SeqCst));
    assert_eq!(f.changes(), said);
    assert_eq!(f.subagents.finished(), finished);
}

/// Agents report a turn's tokens only when it ends, so a child given up on before then has
/// reported none: its report says so, rather than counting nothing without a word (BRUK-160).
#[test]
fn a_child_given_up_on_before_it_reported_its_tokens_says_so() {
    let f = fixture(4, Duration::from_secs(10));
    f.start("delegate_to_reviewer", "stuck quietly");
    assert!(
        f.seen
            .wait_until(SURE, || f.seen.reported.load(Ordering::SeqCst))
    );
    f.subagents.close(Duration::ZERO);
    let finished = f.subagents.finished();
    let [(_, report)] = finished.as_slice() else {
        panic!("{finished:?}");
    };
    assert_eq!(report.outcome, ChildOutcome::Stopped);
    assert_eq!(report.usage, None);
    assert!(report.tokens_unreported);

    f.seen.set(&f.seen.release);
    f.subagents.join_children();
    assert!(f.seen.unstuck.load(Ordering::SeqCst));
}

/// The parent's session options: a model option offering `big-model` (Big) and `fast-model`
/// (Fast), beside a mode option.
fn offering_models() -> Vec<factory_module_api::agent::SessionConfigOption> {
    use factory_module_api::{agent::SessionConfigOption, settings::SelectChoice};
    vec![
        SessionConfigOption::new("mode", "Mode", "default")
            .with_category("mode")
            .with_choice(SelectChoice::new("default", "Default")),
        SessionConfigOption::new("model", "Model", "big-model")
            .with_category("model")
            .with_choice(SelectChoice::new("big-model", "Big"))
            .with_choice(SelectChoice::new("fast-model", "Fast")),
    ]
}

#[test]
fn a_child_runs_on_the_model_its_subagent_asks_for_only_when_the_parents_agent_offers_it() {
    let pick = |model: Option<&str>, not_offered: Option<&str>| ModelPick {
        model: model.map(str::to_owned),
        not_offered: not_offered.map(str::to_owned),
    };
    let models = ChildModels::new(Some("big-model".to_owned()), Vec::new());
    // Before the parent's session is open, nothing is known to be offered.
    assert_eq!(
        models.pick(Some("fast-model")),
        pick(Some("big-model"), Some("fast-model"))
    );
    models.set_offered(&offering_models());
    // By its value or its label, in any case.
    assert_eq!(
        models.pick(Some("fast-model")),
        pick(Some("fast-model"), None)
    );
    assert_eq!(models.pick(Some(" fast ")), pick(Some("fast-model"), None));
    // Asking for none, or to inherit, is the parent's.
    assert_eq!(models.pick(None), pick(Some("big-model"), None));
    assert_eq!(models.pick(Some("inherit")), pick(Some("big-model"), None));
    assert_eq!(models.pick(Some("  ")), pick(Some("big-model"), None));
    // One the agent doesn't offer: the parent's, saying which it asked for.
    assert_eq!(
        models.pick(Some("huge-model")),
        pick(Some("big-model"), Some("huge-model"))
    );
    // A parent left on the agent's default leaves its children on it too.
    let default = ChildModels::new(None, Vec::new());
    default.set_offered(&offering_models());
    assert_eq!(
        default.pick(Some("huge-model")),
        pick(None, Some("huge-model"))
    );
    assert_eq!(default.pick(Some("Big")), pick(Some("big-model"), None));
}

/// A pinned version is offered under an entry labelled as it, as it is for a step (BRUK-909). The
/// child's session asks for the version itself, which it is checked against as it opens: by then
/// the entry can have moved on.
#[test]
fn a_childs_pinned_version_is_offered_under_the_entry_labelled_as_it() {
    use factory_module_api::settings::SelectChoice;
    let pick = |label: &str| {
        let listed = vec![SelectChoice::new("opus", label)];
        ChildModels::new(Some("sonnet".to_owned()), listed).pick(Some("claude-opus-5-5"))
    };
    let pin = Some("claude-opus-5-5".to_owned());
    assert_eq!(
        pick("Opus 5.5"),
        ModelPick {
            model: pin.clone(),
            not_offered: None,
        }
    );
    for label in ["Opus 5.6", "claude-opus-5-5"] {
        assert_eq!(
            pick(label),
            ModelPick {
                model: Some("sonnet".to_owned()),
                not_offered: pin.clone(),
            },
            "{label}"
        );
    }
}

/// A child falls back to the parent's model only when that is another one, so a parent pinned to a
/// version that isn't available never gets its children onto a different one.
#[test]
fn a_child_falls_back_only_to_another_model_than_the_refused_one() {
    let models = ChildModels::new(Some("big-model".to_owned()), Vec::new());
    assert_eq!(
        models.fall_back(Some("fast-model")),
        Some(ModelPick {
            model: Some("big-model".to_owned()),
            not_offered: Some("fast-model".to_owned()),
        })
    );
    assert_eq!(models.fall_back(Some("big-model")), None);
    assert_eq!(models.fall_back(None), None);
}

/// The models the agent's check listed decide, whatever the parent's session offers, so a running
/// step agrees with Validate, which checks against the same list (BRUK-138).
#[test]
fn the_models_the_agents_check_listed_decide_over_the_sessions() {
    use factory_module_api::settings::SelectChoice;
    let listed = vec![
        SelectChoice::new("fast-model", "Fast"),
        SelectChoice::new("new-model", "New"),
    ];
    let models = ChildModels::new(Some("big-model".to_owned()), listed);
    let pick = |wanted: &str| models.pick(Some(wanted));
    // Before the session is open as after, and whatever it offers.
    assert_eq!(pick("New").model.as_deref(), Some("new-model"));
    models.set_offered(&offering_models());
    assert_eq!(pick("new-model").model.as_deref(), Some("new-model"));
    assert_eq!(pick("fast").model.as_deref(), Some("fast-model"));
    // The session offers `big-model`, but the check didn't list it.
    assert_eq!(
        pick("Big"),
        ModelPick {
            model: Some("big-model".to_owned()),
            not_offered: Some("Big".to_owned()),
        }
    );
}

#[test]
fn subagent_settings_take_the_workflows_then_the_projects_then_the_apps() {
    let settings = SubagentSettings {
        project_limit: Some(2),
        app_limit: 3,
        ..SubagentSettings::default()
    };
    assert_eq!(settings.limit_for(Some(1)), 1);
    // A chat has no workflow.
    assert_eq!(settings.limit_for(None), 2);
    let unset = SubagentSettings {
        project_limit: None,
        ..settings
    };
    assert_eq!(unset.limit_for(None), 3);
    assert_eq!(SubagentSettings::default().limit_for(None), 4);
    assert_eq!(
        SubagentSettings::default().wait_limit,
        crate::MAX_SUBAGENT_WAIT
    );
}

#[test]
fn the_parents_calls_of_bruks_tools_are_told_apart_however_its_agent_names_them() {
    use crate::subagents::is_subagent_tool_call;
    use factory_module_api::agent::{ToolCall, ToolKind};
    for title in [
        "bruk: delegate_to_reviewer",
        "mcp.bruk.wait_for_subagents",
        "bruk_delegate_to_test_writer",
        "mcp__bruk__wait_for_subagents",
        "mcp_bruk_delegate_to_helper",
        "mcp_bruk_wait_for_subagents",
    ] {
        assert!(
            is_subagent_tool_call(&ToolCall::new("t", title, ToolKind::Other)),
            "{title}"
        );
    }
    let codex = ToolCall::new("t", "Tool call", ToolKind::Execute).with_raw_input(json!({
        "server": "bruk", "tool": "delegate_to_reviewer", "arguments": { "task": "Look." },
    }));
    assert!(is_subagent_tool_call(&codex));
    for title in [
        "bruk: other_tool",
        "brukish_delegate_to_x",
        "Read src/bruk_wait.rs",
        "linear: wait_for_subagents",
    ] {
        assert!(
            !is_subagent_tool_call(&ToolCall::new("t", title, ToolKind::Other)),
            "{title}"
        );
    }
}

#[test]
fn notices_quote_the_first_line_of_a_task_cut_short() {
    assert_eq!(
        excerpt("  Count the files.\nThen more.  "),
        "Count the files."
    );
    let long = "x".repeat(200);
    let quoted = excerpt(&long);
    assert_eq!(quoted.chars().count(), 161);
    assert!(quoted.ends_with('\u{2026}'));
}

/// A step or reply that went quiet says why, naming the subagents its agent waited for when they
/// had gone quiet too (BRUK-123).
#[test]
fn a_quiet_turn_names_the_subagents_that_went_quiet_with_it() {
    let quiet = Duration::from_secs(1_800);
    assert_eq!(
        quiet_cause("Claude", quiet, &[]),
        "Claude sent nothing for 30 minutes"
    );
    assert_eq!(
        quiet_cause("Codex", quiet, &["Reviewer (reviewer-1)".to_owned()]),
        "Codex did nothing but wait for its subagent Reviewer (reviewer-1), which sent nothing for 30 minutes"
    );
    assert_eq!(
        quiet_cause(
            "Antigravity",
            Duration::from_millis(500),
            &[
                "Reviewer (reviewer-1)".to_owned(),
                "Reviewer (reviewer-2)".to_owned(),
                "Test writer (test-writer-1)".to_owned(),
            ]
        ),
        "Antigravity did nothing but wait for its subagents Reviewer (reviewer-1), Reviewer (reviewer-2) and Test writer (test-writer-1), which sent nothing for 500 ms"
    );
}

#[test]
fn trace_overlapping_helpers_and_never_started_queue_entries() {
    use crate::telemetry::{Operation, Outcome, Role};
    let mut ids = Vec::new();
    for root in [Operation::Chat, Operation::Run] {
        let f = fixture(2, Duration::ZERO);
        let sink = f.telemetry.record("test");
        let parent = f.telemetry.start(root);
        f.tools.handler.set_telemetry(Some(parent.context()));
        let first = f.start("delegate_to_reviewer", "hold");
        f.start("delegate_to_test_writer", "hold");
        assert!(f.seen.wait_until(SURE, || lock(&f.seen.starts).len() == 2));
        f.start("delegate_to_reviewer", "queued");
        f.wait(&[&first]);
        f.subagents.close(Duration::from_secs(1));
        f.subagents.join_children();
        let spans = sink.spans();
        let find = |op| {
            spans
                .iter()
                .filter(move |s| s.operation == op)
                .collect::<Vec<_>>()
        };
        let children = find(Operation::Delegation);
        assert_eq!(children.len(), 3);
        assert!(
            children
                .iter()
                .all(|c| c.parent_id.as_ref() == Some(&parent.context().context.span_id))
        );
        let queued = find(Operation::Queue);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].outcome, Outcome::Cancelled);
        let turns = find(Operation::Turn);
        assert_eq!(turns.len(), 2);
        assert_ne!(
            turns[0].fields.requested_model,
            turns[1].fields.requested_model
        );
        for turn in turns {
            assert_eq!(turn.fields.role, Some(Role::Child));
            assert!(
                children
                    .iter()
                    .any(|c| Some(&c.context.span_id) == turn.parent_id.as_ref()
                        && c.fields.child_id == turn.fields.child_id)
            );
            assert_ne!(turn.fields.child_id, queued[0].fields.child_id);
        }
        let waits = find(Operation::ChildWait);
        assert_eq!(waits[0].outcome, Outcome::Timeout);
        ids.push(waits[0].fields.child_id.clone().unwrap());
    }
    assert_ne!(ids[0], ids[1]);
}
