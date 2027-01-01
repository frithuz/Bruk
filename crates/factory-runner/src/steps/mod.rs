//! Bruk's executors take bound arguments and return raw results. The
//! chart driver owns work identities, accounting, controls and dispatch.

use std::{collections::BTreeMap, path::PathBuf};

use secrecy::{ExposeSecret, SecretString};

use factory_module_api::agent::UsageReport;
use factory_modules::telemetry::{Context, Operation as Op, Outcome as End, Span};
use factory_secrets::{ResolvedSecrets, RunSecretsCache, SecretProblem, SecretRedactor};
use factory_types::ResolvedCommandPath;
use factory_workflows::{
    node_path::NodePath,
    run_hold::StepSettingsChange,
    workflow_run::{
        StepGitInfo, StepTranscriptEntry, TerminalBadgeTone, TerminalLine, ToolStatusTone,
    },
};

use crate::{RunControlHandle, RunnerError, RunnerEvent, WorkflowRunRequest, git::RunDiffBase};

mod agent;
mod approval_gate;
pub(crate) mod artifacts;
mod audit;

mod issue;
mod module_step;
mod operation;
mod output;
pub(crate) mod publication;
mod revision;
mod shell;

#[cfg(test)]
pub(crate) mod tests;

/// A kind of step, which runs on its own.
pub(crate) trait Step {
    /// Runs the step in `env` as `input` says, sending its events as it goes, and says how it
    /// ended.
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult;
}

/// What every step of a run runs with.
pub(crate) struct StepEnv<'a> {
    pub(crate) request: &'a WorkflowRunRequest,
    pub(crate) store: Option<std::sync::Arc<dyn factory_workflow_runtime::journal::Store>>,
    pub(crate) telemetry: Option<Context>,
    pub(crate) waited_ns: u64,
    /// The `PATH` the run's shell steps, agents and module steps get, read once
    /// when the run started (BRUK-225).
    pub(crate) command_path: &'a ResolvedCommandPath,
    /// What stops the step, and the gates and steering notes it takes: the step's own handle on
    /// the run's control (BRUK-175), which the run's Stop stops too.
    pub(crate) control: RunControlHandle,
    /// Where the steps' events go.
    pub(crate) tx: &'a crate::recording::EventSender,
    /// The run's own worktree, or the project's checkout; for a step in a writing lane of a
    /// parallel block, its lane's copy of it (BRUK-176).
    pub(crate) working_dir: PathBuf,
    /// The writing lane whose copy the step works in, if it does (BRUK-176).
    pub(crate) lane: Option<LaneScope>,
    pub(crate) branch_name: &'a str,
    pub(crate) is_isolated_worktree: bool,
    /// Other lanes may use this step's working directory at the same time.
    pub(crate) shared_working_dir: bool,
    /// What the run's diff is taken against: where its working directory stood when it started.
    pub(crate) diff_base: RunDiffBase,
    /// Per-run secret cache; cleared and zeroized on ApprovalGate suspension.
    pub(crate) secrets_cache: RunSecretsCache,
    /// Structured redactor built from all resolved secrets used in this run (`run_secrets`). It
    /// only ever gains values, so whatever any step could show stays covered to the end of the
    /// run, its final error included.
    pub(crate) redactor: SecretRedactor,
    /// Every secret resolved during the run, under the label its placeholder shows.
    /// Values stay redacted even if a later step resolves different secrets or a secret
    /// changes during an approval gate. Only `secrets_cache` is zeroized at the gate.
    pub(crate) run_secrets: Vec<(String, SecretString)>,
    /// What the run's steps have used so far.
    pub(crate) usage: RunUsageTotals,
}

impl<'a> StepEnv<'a> {
    fn waited(&mut self, span: Option<Span>, end: End) {
        if let Some(span) = span {
            let now = span.context().telemetry().now_ns();
            self.waited_ns = self
                .waited_ns
                .saturating_add(now.saturating_sub(span.start_ns()));
            span.finish(end);
        }
    }

    fn wait_for_gate(&mut self) -> crate::GateDecision {
        use crate::GateDecision;
        let span = self.telemetry.as_ref().map(|t| t.child(Op::Approval));
        let decision = self.control.wait_for_gate();
        self.waited(
            span,
            match &decision {
                GateDecision::Stop if self.control.is_held() => End::Held,
                GateDecision::Stop => End::Cancelled,
                GateDecision::RequestChanges { .. } => End::Denied,
                _ => End::Success,
            },
        );
        decision
    }

    /// A copy of this environment for a step that runs on its own thread, maybe beside others
    /// (BRUK-175), with `control` its own: it starts with the run's secrets and redactor, and
    /// counts what it uses from nothing. [`Self::absorb`] takes back what it found.
    pub(crate) fn fork(&self, control: RunControlHandle) -> StepEnv<'a> {
        StepEnv {
            store: self.store.clone(),
            telemetry: None,
            waited_ns: 0,
            request: self.request,
            command_path: self.command_path,
            control,
            tx: self.tx,
            working_dir: self.working_dir.clone(),
            lane: self.lane.clone(),
            branch_name: self.branch_name,
            is_isolated_worktree: self.is_isolated_worktree,
            shared_working_dir: self.shared_working_dir,
            diff_base: self.diff_base.clone(),
            secrets_cache: self.secrets_cache.clone(),
            redactor: self.redactor.clone(),
            run_secrets: self.run_secrets.clone(),
            usage: RunUsageTotals::default(),
        }
    }

    /// Takes back what a step's copy of this environment ([`Self::fork`]) found: the secrets it
    /// resolved, for the redactor to cover, and what it used.
    pub(crate) fn absorb(&mut self, fork: StepEnv<'_>) {
        let StepEnv {
            secrets_cache,
            run_secrets,
            usage,
            ..
        } = fork;
        self.redact_secrets(
            run_secrets
                .iter()
                .map(|(label, value)| (label.as_str(), value)),
        );
        self.secrets_cache.absorb(secrets_cache);
        self.usage.absorb(usage);
    }

    /// Adds the secrets a step resolved to the run's redactor.
    pub(crate) fn redact_resolved(&mut self, resolved: &ResolvedSecrets) {
        self.redact_secrets(resolved.secret_values());
    }

    /// Adds the values the run hasn't seen yet and rebuilds the redactor when there are any. A
    /// value seen before keeps the label it came with first.
    fn redact_secrets<'s>(
        &mut self,
        secrets: impl IntoIterator<Item = (&'s str, &'s SecretString)>,
    ) {
        let known = self.run_secrets.len();
        for (label, value) in secrets {
            let raw = value.expose_secret();
            if !self
                .run_secrets
                .iter()
                .any(|(_, seen)| seen.expose_secret() == raw)
            {
                self.run_secrets.push((label.to_owned(), value.clone()));
            }
        }
        if self.run_secrets.len() > known {
            self.redactor = SecretRedactor::from_secrets(
                self.run_secrets
                    .iter()
                    .map(|(label, value)| (label.as_str(), value)),
            );
        }
    }
}

/// The writing lane of a parallel block whose copy of the run's files a step works in (BRUK-176):
/// what the step changes there is the lane's, which its live diff shows.
#[derive(Debug, Clone)]
pub(crate) struct LaneScope {
    /// The block's place in the workflow.
    pub(crate) block: NodePath,
    /// The block's name.
    pub(crate) block_name: String,
    /// The lane's id.
    pub(crate) lane: String,
    /// A git tree of the directory the block works in, as it was when the block started.
    pub(crate) start: String,
}

/// The identity already committed by the coordinator. An issue source
/// must still belong to the same module when the worker reserves it.
pub(crate) struct StepDispatch {
    pub(crate) id: factory_module_api::verification::OperationId,
    pub(crate) module: Option<factory_module_api::ModuleId>,
    pub(crate) files: artifacts::BoundFiles,
    pub(crate) conversation: Option<factory_workflow_runtime::conversation::Conversation>,
}

/// What a step runs as besides its definition, as the runner gives it from where the run is in its
/// statechart.
pub(crate) struct StepInput<'a> {
    pub(crate) machine: Option<(&'a factory_workflows::machine::Work, &'a StepDispatch)>,
    /// Its number in the run, which its events carry.
    pub(crate) index: usize,
    /// Its place in the workflow (BRUK-164), which its events carry beside its number.
    pub(crate) path: NodePath,
    /// Optional progress metadata. The chart decides when work repeats.
    pub(crate) attempt: Option<u32>,
    /// Optional upper bound for the displayed progress.
    pub(crate) max_attempts: Option<u32>,
}

pub(crate) struct ConversationTurn {
    pub identity: factory_workflow_runtime::conversation::Identity,
    pub questions: Vec<factory_types::AgentQuestion>,
    pub usage: factory_workflows::RunUsage,
    pub elapsed_ms: u64,
}

/// How a step ended.
pub(crate) struct StepResult {
    /// What it gave, or why it failed, stopped or held the run. A step that holds the run at
    /// itself leaves the agent steps the run will definitely reach
    /// ([`RunHeldAt::ahead`](crate::RunHeldAt::ahead)) to the runner.
    pub(crate) outcome: Result<StepOutput, RunnerError>,
    /// What it changed in the agents' settings, hooks or rules (BRUK-154), however it ended: the
    /// run stops before its next agent step until someone keeps the change or undoes it.
    pub(crate) settings_change: Option<StepSettingsChange>,
    pub(crate) turn: Option<ConversationTurn>,
}

impl From<Result<StepOutput, RunnerError>> for StepResult {
    fn from(outcome: Result<StepOutput, RunnerError>) -> Self {
        Self {
            outcome,
            settings_change: None,
            turn: None,
        }
    }
}

/// What a step that ran to its end gave.
#[derive(Debug, Default)]
pub(crate) struct StepOutput {
    /// The result presented to the machine.
    pub(crate) capture: StepOutputCapture,
    /// What the steps after it read as `steps.<id>.<field>`, by `<id>.<field>`.
    pub(crate) outputs: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub(crate) struct StepOutputCapture {
    pub(crate) exit_code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) output: String,
}

/// The `exit_code`, `stdout`, `stderr` and `output` the steps after step `step_id` read.
pub(crate) fn step_outputs(
    step_id: &str,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    output: &str,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        (format!("{step_id}.exit_code"), exit_code.to_string()),
        (format!("{step_id}.stdout"), stdout.to_owned()),
        (format!("{step_id}.stderr"), stderr.to_owned()),
        (format!("{step_id}.output"), output.to_owned()),
    ])
}

/// What a run's steps have used so far: its tokens, and what its steps reported costing.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunUsageTotals {
    pub(crate) tokens: u64,
    /// In millionths of a dollar, so that steps costing a fraction of a cent each still add up.
    pub(crate) cost_micros: u64,
    /// Some of `cost_micros` is an agent's own figure at list prices rather than billed.
    pub(crate) cost_is_estimate: bool,
    /// How much of `cost_micros` is such an estimate.
    pub(crate) estimated_cost_micros: u64,
    /// Some of the run's steps used tokens without reporting a cost: Bruk keeps no price list,
    /// so `cost_micros` covers only the steps that reported one.
    pub(crate) cost_unreported: bool,
}

impl RunUsageTotals {
    /// Adds what a step that ran on its own thread used ([`StepEnv::fork`]).
    pub(crate) fn absorb(&mut self, other: RunUsageTotals) {
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.cost_micros = self.cost_micros.saturating_add(other.cost_micros);
        self.cost_is_estimate |= other.cost_is_estimate;
        self.estimated_cost_micros = self
            .estimated_cost_micros
            .saturating_add(other.estimated_cost_micros);
        self.cost_unreported |= other.cost_unreported;
    }

    /// Counts what one turn, subagent or module step reported using toward the run, and says
    /// what it counted. Tokens it reported no cost for count with none: Bruk keeps no price list,
    /// so the run's cost then covers only the steps that reported one.
    pub(crate) fn count(&mut self, usage: Option<&UsageReport>) -> StepUsage {
        let tokens = usage.map_or(0, UsageReport::total_tokens);
        let reported = usage.and_then(|usage| usage.cost_micros);
        let cost_micros = reported.unwrap_or(0);
        let cost_is_estimate = reported.is_some() && usage.is_some_and(|u| u.cost_is_estimate);
        let cost_unreported = tokens > 0 && reported.is_none();
        self.tokens = self.tokens.saturating_add(tokens);
        self.cost_micros = self.cost_micros.saturating_add(cost_micros);
        self.cost_is_estimate |= cost_is_estimate;
        if cost_is_estimate {
            self.estimated_cost_micros = self.estimated_cost_micros.saturating_add(cost_micros);
        }
        self.cost_unreported |= cost_unreported;
        StepUsage {
            tokens,
            cost_micros,
            cost_is_estimate,
            cost_unreported,
        }
    }
}

/// What a step used, as it reported it: for an agent step, every one of its sessions' turns and its
/// subagents' (a step can start again without servers that didn't start after its first session
/// already used tokens).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StepUsage {
    pub(crate) tokens: u64,
    /// In millionths of a dollar, as agents report it, so that cheap turns still add up.
    pub(crate) cost_micros: u64,
    pub(crate) cost_is_estimate: bool,
    /// It used tokens without reporting what they cost.
    pub(crate) cost_unreported: bool,
}

impl StepUsage {
    /// Adds what another of the step's turns, or one of its subagents, used.
    pub(crate) fn add(&mut self, used: StepUsage) {
        self.tokens = self.tokens.saturating_add(used.tokens);
        self.cost_micros = self.cost_micros.saturating_add(used.cost_micros);
        self.cost_is_estimate |= used.cost_is_estimate;
        self.cost_unreported |= used.cost_unreported;
    }
}

/// What the step inspector shows about where a step runs.
pub(crate) fn current_git_info(env: &StepEnv<'_>) -> StepGitInfo {
    StepGitInfo {
        mode_badge: if env.is_isolated_worktree {
            "Worktree".to_owned()
        } else {
            "Checkout".to_owned()
        },
        machine: "This Mac".to_owned(),
        branch: env.branch_name.to_owned(),
        checkout: env
            .working_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_owned(),
        working_dir: env.working_dir.display().to_string(),
    }
}

/// Sends what the run has changed so far, redacted, when it has changed anything; for a step in a
/// writing lane, what its lane has changed in its copy since the block started (BRUK-176).
pub(crate) fn emit_live_diffs(env: &StepEnv<'_>) {
    let clear = crate::changes::observe(env, crate::changes::Point::Progress);
    if let Some(lane) = &env.lane {
        let mut diffs = crate::git::run_diffs(
            &env.working_dir,
            &lane.start,
            &env.diff_base.scratch_index,
            &env.request.run_id,
        );
        env.redactor.redact_diffs(&mut diffs);
        if clear || !diffs.is_empty() {
            let _ = env.tx.send(RunnerEvent::LaneDiffUpdated {
                block: lane.block.clone(),
                block_name: lane.block_name.clone(),
                lane: lane.lane.clone(),
                diffs,
            });
        }
        return;
    }
    let mut diffs = env.diff_base.collect(&env.working_dir, &env.request.run_id);
    env.redactor.redact_diffs(&mut diffs);
    // A run can revert the entire PR, clearing the initial diff.
    if clear || !diffs.is_empty() || env.request.pull_request.is_some() {
        let _ = env.tx.send(RunnerEvent::DiffUpdated { diffs });
    }
}

/// Shows a secret problem in the step's transcript and passes it on for notifications.
pub(crate) fn report_secret_problem(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    step_title: &str,
    problem: SecretProblem,
) {
    let _ = env.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        node_path: node_path.clone(),
        entry: StepTranscriptEntry::SecretProblem {
            record: None,
            problem: problem.clone(),
        },
    });
    let _ = env.tx.send(RunnerEvent::SecretProblem {
        step_index: Some(step_index),
        node_path: Some(node_path.clone()),
        step_title: step_title.to_owned(),
        problem,
    });
}

/// Says in the step's transcript that its commands run with Bruk's own `PATH`, and why, when the
/// project wanted the login shell's and it couldn't be read (BRUK-225), unless the project's
/// variables set a `PATH` of their own.
pub(crate) fn report_command_path_problem(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
) {
    if env.request.project_env.contains_key("PATH") {
        return;
    }
    if let Some(notice) = env.command_path.notice() {
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            node_path: node_path.clone(),
            entry: StepTranscriptEntry::Notice {
                record: None,
                message: env.redactor.redact(&notice),
            },
        });
    }
}

/// Where the `PATH` a step's commands run with comes from: the first of these that has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathSource {
    /// The step's `env:`.
    Step,
    /// The project's variables.
    Project,
    /// The login shell's, which the run read when it started.
    LoginShell,
    /// Bruk's own, because the project doesn't inherit the login shell's.
    Bruk,
    /// Bruk's own, because the login shell's couldn't be read.
    BrukUnread,
}

impl PathSource {
    pub(crate) fn of(in_step: bool, in_project: bool, env: &StepEnv<'_>) -> Self {
        if in_step {
            Self::Step
        } else if in_project {
            Self::Project
        } else if env.command_path.login_shell.is_some() {
            Self::LoginShell
        } else if env.command_path.wants_login_shell() {
            Self::BrukUnread
        } else {
            Self::Bruk
        }
    }

    /// What the step inspector's Config row says of it.
    pub(crate) fn card_label(self) -> &'static str {
        match self {
            Self::Step => "step's PATH",
            Self::Project => "project's PATH",
            Self::LoginShell => "login shell PATH",
            Self::Bruk | Self::BrukUnread => "Bruk's PATH",
        }
    }

    /// Which `PATH` `who` (`it`, `the step`) looked on for a command it couldn't find, as a
    /// sentence the `PATH` itself follows, after a colon. When the project doesn't inherit the
    /// login shell's, it says where to turn that on.
    pub(crate) fn looked_on(self, who: &str) -> String {
        let said = match self {
            Self::Step => format!("{who} looked on the PATH the step's env: sets"),
            Self::Project => format!("{who} looked on the project's PATH variable"),
            Self::LoginShell => format!("{who} looked on your login shell's PATH"),
            Self::Bruk => format!(
                "Inherit host PATH and toolchain shims is off in Project Settings › Environment, so {who} looked on Bruk's own PATH"
            ),
            Self::BrukUnread => format!(
                "{who} looked on Bruk's own PATH, since your login shell's couldn't be read"
            ),
        };
        let mut chars = said.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        }
    }
}

/// How many lines of what a command printed to stdout its `Run` entry shows.
const RUN_ENTRY_STDOUT_LINES: usize = 80;

/// How many lines of what a command printed to stderr its `Run` entry shows, after its stdout.
const RUN_ENTRY_STDERR_LINES: usize = 40;

/// Keep the command's opening context and final diagnostics within the stream's line budget.
fn append_stream(
    output: &mut Vec<TerminalLine>,
    lines: &[String],
    limit: usize,
    badge: Option<&str>,
) {
    let line = |text: &str| TerminalLine {
        badge: badge.map(str::to_owned),
        badge_tone: TerminalBadgeTone::Info,
        text: operation::preview(text, 1024),
        muted_suffix: None,
    };
    if lines.len() <= limit {
        output.extend(lines.iter().map(|text| line(text)));
        return;
    }
    let head = limit / 2;
    let omitted = lines.len() - limit + 1; // The marker takes one line.
    output.extend(lines[..head].iter().map(|text| line(text)));
    output.push(line(&format!("… {omitted} lines omitted …")));
    output.extend(lines[head + omitted..].iter().map(|text| line(text)));
}

/// The caller redacts both streams. The exit code determines the command's status.
pub(crate) fn run_entry(
    target: String,
    exit_code: Option<i32>,
    stdout: &[String],
    stderr: &[String],
) -> StepTranscriptEntry {
    let mut output_lines = Vec::new();
    append_stream(&mut output_lines, stdout, RUN_ENTRY_STDOUT_LINES, None);
    append_stream(
        &mut output_lines,
        stderr,
        RUN_ENTRY_STDERR_LINES,
        Some("stderr"),
    );
    StepTranscriptEntry::ToolCall {
        record: None,
        verb: "Run".to_owned(),
        target,
        status_text: exit_code.map_or_else(|| "stopped".into(), |code| format!("exit {code}")),
        status_tone: if exit_code == Some(0) {
            ToolStatusTone::Success
        } else {
            ToolStatusTone::Error
        },
        output_lines,
        expanded: exit_code != Some(0),
    }
}

/// A finished child's output as lines, with bytes that aren't UTF-8 replaced rather than ending
/// the output there.
pub(crate) fn output_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::to_owned)
        .collect()
}

pub(crate) fn truncate_for_prompt(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}
