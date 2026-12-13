//! Per-project Workflows overview domain model, run-outcome strip, step summaries,
//! template constructors, and mocked fixtures matching `12 Workflows.png`.

use factory_types::{ProviderLabel, WorkKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::definitions::{
    BrukCatalog, DefinitionOrigin, WorkflowDef, WorkflowInputSpec, WorkflowNodeDef, issue_problem,
};

/// Segmented filter tabs shown above the workflows table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowsFilter {
    #[default]
    All,
    Active,
    PicksUpIssues,
    Drafts,
}

impl WorkflowsFilter {
    pub const ALL: &'static [Self] = &[Self::All, Self::Active, Self::PicksUpIssues, Self::Drafts];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::PicksUpIssues => "Picks up issues",
            Self::Drafts => "Drafts",
        }
    }

    pub fn test_id(self) -> &'static str {
        match self {
            Self::All => "wfo-filter-all",
            Self::Active => "wfo-filter-active",
            Self::PicksUpIssues => "wfo-filter-issues",
            Self::Drafts => "wfo-filter-drafts",
        }
    }
}

/// Sort options in the `Sort by` dropdown above the workflows table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowsSort {
    #[default]
    LastRun,
    Name,
    Status,
    AverageCost,
}

impl WorkflowsSort {
    pub const ALL: &'static [Self] = &[Self::LastRun, Self::Name, Self::Status, Self::AverageCost];

    pub fn value(self) -> &'static str {
        match self {
            Self::LastRun => "last_run",
            Self::Name => "name",
            Self::Status => "status",
            Self::AverageCost => "average_cost",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LastRun => "Last run",
            Self::Name => "Name",
            Self::Status => "Status",
            Self::AverageCost => "Average cost",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "name" => Self::Name,
            "status" => Self::Status,
            "average_cost" => Self::AverageCost,
            _ => Self::LastRun,
        }
    }
}

/// Outcome cell rendered in the 10-slot `Last 10 runs` strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcomeDot {
    Succeeded,
    FailedOrStopped,
    RunningOrWaiting,
    NoneYet,
}

impl RunOutcomeDot {
    /// The dot of a run that is or ended in `state`: a run held before a step still waits.
    pub fn of(state: crate::RunExecutionState) -> Self {
        use crate::RunExecutionState as State;
        match state {
            State::Succeeded => Self::Succeeded,
            State::Failed | State::Stopped => Self::FailedOrStopped,
            State::Running
            | State::Paused
            | State::NeedsApproval
            | State::Frozen
            | State::NeedsSignIn
            | State::TimedOut
            | State::SettingsChanged
            | State::Interrupted
            | State::MergeConflict => Self::RunningOrWaiting,
        }
    }
}

/// Visual tone for the `Now` column in the workflows table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowNowTone {
    Warning,
    Running,
    Muted,
}

/// Visual tone for an individual run row in the inspector's `Recent runs` list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecentRunStatus {
    Running,
    NeedsYou,
    Done,
    Failed,
    /// Stopped before a step whose agent or model can't be reached (BRUK-105).
    Frozen,
    /// Stopped before a step whose agent needs signing in again.
    NeedsSignIn,
    /// Stopped at an agent step that went quiet for the project's step timeout (BRUK-116).
    TimedOut,
    /// Stopped before an agent step, as an earlier step changed the agents' settings (BRUK-154).
    SettingsChanged,
    /// Held at a parallel block's join, as its lanes' changes conflict (BRUK-176).
    Interrupted,
    MergeConflict,
}

impl RecentRunStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::NeedsYou => "Needs you",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Frozen => "Frozen",
            Self::NeedsSignIn => "Needs sign-in",
            Self::TimedOut => "Timed out",
            Self::SettingsChanged => "Agent settings changed",
            Self::Interrupted => "Interrupted",
            Self::MergeConflict => "Merge conflict",
        }
    }

    /// How a run that is or ended in `state` shows among a workflow's recent runs.
    pub fn of(state: crate::RunExecutionState) -> Self {
        use crate::RunExecutionState as State;
        match state {
            State::Succeeded => Self::Done,
            State::Failed | State::Stopped => Self::Failed,
            State::NeedsApproval => Self::NeedsYou,
            State::Running | State::Paused => Self::Running,
            State::Frozen => Self::Frozen,
            State::NeedsSignIn => Self::NeedsSignIn,
            State::TimedOut => Self::TimedOut,
            State::SettingsChanged => Self::SettingsChanged,
            State::Interrupted => Self::Interrupted,
            State::MergeConflict => Self::MergeConflict,
        }
    }
}

/// One step item rendered in the right-hand inspector's `Steps` section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStepPreview {
    pub number: u32,
    pub name: String,
    pub actor: String,
}

/// Either a standalone step or a loop block containing child steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowStepGroup {
    Single(WorkflowStepPreview),
    Loop {
        title: String,
        condition_label: String,
        steps: Vec<WorkflowStepPreview>,
    },
    /// A branch (BRUK-173): its cases, then its `else:`, each with its steps.
    Branch {
        title: String,
        cases: Vec<WorkflowCasePreview>,
    },
    /// A parallel block (BRUK-175): its lanes, each labelled with its id, with its steps.
    Parallel {
        title: String,
        lanes: Vec<WorkflowCasePreview>,
    },
}

/// One of a branch's cases as the Workflows page lists it: what `{{ steps.<branch>.case }}` gives
/// once the branch takes it (`else` for its `else:`), and its steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowCasePreview {
    pub label: String,
    pub steps: Vec<WorkflowStepPreview>,
}

/// One recent run card displayed at the bottom of the workflow inspector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowRecentRun {
    /// The run's id, which opens that run (BRUK-218); empty for Demo Mode's sample runs, which
    /// have none.
    #[serde(default)]
    pub run_id: String,
    pub run_number: u32,
    pub summary: String,
    pub status: RecentRunStatus,
}

/// Starter templates presented in the `Start from a template` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTemplateKind {
    Blank,
    FixAnIssue,
    ReviewPullRequest,
}

impl WorkflowTemplateKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Blank => "Blank workflow",
            Self::FixAnIssue => "Fix an issue",
            Self::ReviewPullRequest => "Review a pull request",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Blank => "Start with one step",
            Self::FixAnIssue => "Plan, fix in a loop, review, PR",
            Self::ReviewPullRequest => "Approve before posting findings",
        }
    }

    pub fn test_id(self) -> &'static str {
        match self {
            Self::Blank => "wfo-template-blank",
            Self::FixAnIssue => "wfo-template-fix-issue",
            Self::ReviewPullRequest => "wfo-template-review-pr",
        }
    }
}

/// One workflow row and its full inspector specification on the Workflows overview page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowOverviewEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub is_draft: bool,
    /// Its inputs, which Run… asks for and intake fills, by name.
    #[serde(default)]
    pub inputs: Vec<WorkflowInputSpec>,
    /// Exactly 10 cells (left = oldest, right = most recent).
    pub last_ten_runs: Vec<RunOutcomeDot>,
    pub last_run_caption: String,
    /// Lower means more recent (used by `Last run` sort); `u32::MAX` for never run.
    pub last_run_order: u32,
    pub now_label: String,
    pub now_tone: WorkflowNowTone,
    pub active_runs: u32,
    pub needs_you_runs: u32,
    pub median_run_label: String,
    pub average_cost_cents: Option<u32>,
    pub edited_label: String,
    pub step_groups: Vec<WorkflowStepGroup>,
    pub recent_runs: Vec<WorkflowRecentRun>,
    #[serde(default)]
    pub origin: Option<DefinitionOrigin>,
}

impl WorkflowOverviewEntry {
    /// Returns a compact layer badge (`Built-in`, `Definition pack · <name>`, `Project`) for
    /// catalog workflows.
    pub fn origin_badge(&self) -> Option<String> {
        self.origin.as_ref().map(DefinitionOrigin::badge_label)
    }

    /// Why an issue can't run it, if it can't, to follow "An issue can't run it: " (see
    /// [`issue_problem`]).
    pub fn issue_problem(&self) -> Option<String> {
        issue_problem(&self.inputs)
    }

    /// Whether intake can send it issues: it has an input of type `issue` and no other required
    /// input without a default.
    pub fn takes_issues(&self) -> bool {
        self.issue_problem().is_none()
    }

    /// How a run of it starts: `"Intake or Run…"` for one an issue can run, else `"Run… only"`.
    pub fn starts_from_label(&self) -> &'static str {
        if self.takes_issues()
            || crate::intake_problem(&self.inputs, WorkKind::PullRequest).is_none()
        {
            "Intake or Run…"
        } else {
            "Run… only"
        }
    }

    /// Its inputs as the table lists them: `issue · issue`, `version · required`,
    /// `test_command`; `"No inputs"` when it has none.
    pub fn input_lines(&self) -> Vec<String> {
        if self.inputs.is_empty() {
            return vec!["No inputs".to_owned()];
        }
        self.inputs
            .iter()
            .map(|input| {
                let mut line = input.name.clone();
                if input.work_kind.is_some() {
                    line.push_str(" · ");
                    line.push_str(input.type_label());
                }
                if input.needs_value() {
                    line.push_str(" · required");
                }
                line
            })
            .collect()
    }

    pub fn is_active_now(&self) -> bool {
        self.active_runs > 0 || self.needs_you_runs > 0
    }

    pub fn average_cost_display(&self) -> String {
        match self.average_cost_cents {
            Some(cents) => format!("${}.{:02}", cents / 100, cents % 100),
            None => "—".to_owned(),
        }
    }

    pub fn status_sort_rank(&self) -> u8 {
        if self.needs_you_runs > 0 {
            0
        } else if self.active_runs > 0 {
            1
        } else if !self.is_draft {
            2
        } else {
            3
        }
    }

    pub fn matches_filter(&self, filter: WorkflowsFilter) -> bool {
        match filter {
            WorkflowsFilter::All => true,
            WorkflowsFilter::Active => self.is_active_now(),
            WorkflowsFilter::PicksUpIssues => self.takes_issues(),
            WorkflowsFilter::Drafts => self.is_draft,
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        self.name.to_ascii_lowercase().contains(&q)
            || self.description.to_ascii_lowercase().contains(&q)
            || self.now_label.to_ascii_lowercase().contains(&q)
            || self
                .inputs
                .iter()
                .any(|input| input.name.to_ascii_lowercase().contains(&q))
    }

    fn push_run_dot(&mut self, dot: RunOutcomeDot) {
        if self.last_ten_runs.len() >= 10 {
            self.last_ten_runs.remove(0);
        }
        self.last_ten_runs.push(dot);
        while self.last_ten_runs.len() < 10 {
            self.last_ten_runs.insert(0, RunOutcomeDot::NoneYet);
        }
    }

    fn refresh_now_label(&mut self) {
        if self.is_draft && self.active_runs == 0 && self.needs_you_runs == 0 {
            self.now_label = "Draft".to_owned();
            self.now_tone = WorkflowNowTone::Muted;
        } else if self.needs_you_runs > 0 {
            self.now_label = format!(
                "{} active · {} needs you",
                self.active_runs.max(self.needs_you_runs),
                self.needs_you_runs
            );
            self.now_tone = WorkflowNowTone::Warning;
        } else if self.active_runs > 0 {
            self.now_label = format!("{} running", self.active_runs);
            self.now_tone = WorkflowNowTone::Running;
        } else {
            self.now_label = "Idle".to_owned();
            self.now_tone = WorkflowNowTone::Muted;
        }
    }
}

/// Errors produced by workflow overview mutations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkflowsOverviewError {
    #[error("workflow name cannot be empty")]
    EmptyName,
    #[error("workflow '{0}' was not found")]
    NotFound(String),
    #[error("file path cannot be empty")]
    EmptyImportPath,
}

/// Complete workflows overview state for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorkflowsOverview {
    pub project_name: String,
    pub workflows: Vec<WorkflowOverviewEntry>,
    /// Running count shown in the header subtitle (`api-gateway · 6 workflows · 2 running`).
    pub running_count: u32,
    pub next_run_number: u32,
    next_custom_seq: u32,
}

impl ProjectWorkflowsOverview {
    /// Clean empty workflows overview for a project with no workflows yet.
    pub fn empty(project_name: &str) -> Self {
        Self {
            project_name: project_name.to_owned(),
            workflows: Vec::new(),
            running_count: 0,
            next_run_number: 1,
            next_custom_seq: 1,
        }
    }

    /// Builds a real workflows overview directly from a resolved 3-layer [`BrukCatalog`].
    pub fn from_catalog(project_name: &str, catalog: &BrukCatalog) -> Self {
        let workflows = catalog
            .effective_workflows()
            .into_iter()
            .map(|wf| workflow_entry_from_def(wf, catalog))
            .collect();
        Self {
            project_name: project_name.to_owned(),
            workflows,
            running_count: 0,
            next_run_number: 1,
            next_custom_seq: 1,
        }
    }

    /// Builds a mocked workflows overview tailored to `project_name`.
    ///
    /// `"api-gateway"` matches `12 Workflows.png` verbatim; other sample and
    /// user-registered projects receive tailored mocked workflow catalogs.
    pub fn for_project(project_name: &str) -> Self {
        match project_name {
            "api-gateway" => Self::sample_api_gateway(),
            "marketing-site" => Self::sample_marketing_site(),
            "mobile-app" => Self::sample_mobile_app(),
            other => Self::sample_generic(other),
        }
    }

    /// Reference fixture for `api-gateway` matching `12 Workflows.png`.
    pub fn sample_api_gateway() -> Self {
        use RunOutcomeDot::{
            FailedOrStopped as F, NoneYet as N, RunningOrWaiting as R, Succeeded as S,
        };

        Self {
            project_name: "api-gateway".to_owned(),
            running_count: 2,
            next_run_number: 45,
            next_custom_seq: 1,
            workflows: vec![
                WorkflowOverviewEntry {
                    id: "fix-issue".to_owned(),
                    name: "Fix issue".to_owned(),
                    description: "Plans, fixes until tests pass, then opens a PR".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![S, S, F, S, S, S, R, S, S, S],
                    last_run_caption: "Last run 3 min ago".to_owned(),
                    last_run_order: 1,
                    now_label: "2 active · 1 needs you".to_owned(),
                    now_tone: WorkflowNowTone::Warning,
                    active_runs: 2,
                    needs_you_runs: 1,
                    median_run_label: "14 min".to_owned(),
                    average_cost_cents: Some(112),
                    edited_label: "Today by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Read issue & plan".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Loop {
                            title: "Fix until tests pass · max 5".to_owned(),
                            condition_label: "until pass".to_owned(),
                            steps: vec![
                                WorkflowStepPreview {
                                    number: 2,
                                    name: "Implement fix".to_owned(),
                                    actor: "Codex".to_owned(),
                                },
                                WorkflowStepPreview {
                                    number: 3,
                                    name: "Run tests".to_owned(),
                                    actor: "Shell".to_owned(),
                                },
                            ],
                        },
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 4,
                            name: "Review gate".to_owned(),
                            actor: "You".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 5,
                            name: "Open pull request".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 6,
                            name: "Comment on issue".to_owned(),
                            actor: "Issue source".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 44,
                            summary: "Issue #325 · Move CI to Node 24".to_owned(),
                            status: RecentRunStatus::Running,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 41,
                            summary: "Issue #318 · Flaky session test".to_owned(),
                            status: RecentRunStatus::NeedsYou,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 38,
                            summary: "Issue #310 · 429 on burst".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 36,
                            summary: "Issue #301 · Header casing".to_owned(),
                            status: RecentRunStatus::Failed,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "triage-new-issues".to_owned(),
                    name: "Triage new issues".to_owned(),
                    description: "Labels, asks for repro steps, sizes the work".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![S, S, S, S, S, S, S, S, S, R],
                    last_run_caption: "Last run 6 min ago".to_owned(),
                    last_run_order: 2,
                    now_label: "1 running".to_owned(),
                    now_tone: WorkflowNowTone::Running,
                    active_runs: 1,
                    needs_you_runs: 0,
                    median_run_label: "4 min".to_owned(),
                    average_cost_cents: Some(28),
                    edited_label: "3 days ago by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Classify issue & area".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Check repro details".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Apply labels & size".to_owned(),
                            actor: "Issue source".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 43,
                            summary: "Issue #322 · Expose rate-limit headers".to_owned(),
                            status: RecentRunStatus::Running,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 39,
                            summary: "Issue #314 · Add OIDC audience check".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 35,
                            summary: "Issue #305 · Timeout on cold start".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "dependency-upgrade".to_owned(),
                    name: "Dependency upgrade".to_owned(),
                    description: "Upgrades one dependency and fixes fallout".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![N, N, F, S, S, S, S, F, S, R],
                    last_run_caption: "Last run 22 min ago".to_owned(),
                    last_run_order: 3,
                    now_label: "1 running".to_owned(),
                    now_tone: WorkflowNowTone::Running,
                    active_runs: 1,
                    needs_you_runs: 0,
                    median_run_label: "19 min".to_owned(),
                    average_cost_cents: Some(184),
                    edited_label: "Last week by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Bump package & lockfile".to_owned(),
                            actor: "Shell".to_owned(),
                        }),
                        WorkflowStepGroup::Loop {
                            title: "Repair breaking changes · max 3".to_owned(),
                            condition_label: "until pass".to_owned(),
                            steps: vec![
                                WorkflowStepPreview {
                                    number: 2,
                                    name: "Update call sites".to_owned(),
                                    actor: "Codex".to_owned(),
                                },
                                WorkflowStepPreview {
                                    number: 3,
                                    name: "Run test suite".to_owned(),
                                    actor: "Shell".to_owned(),
                                },
                            ],
                        },
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 4,
                            name: "Open upgrade PR".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 40,
                            summary: "Bump fastify 4.28 → 5.1".to_owned(),
                            status: RecentRunStatus::Running,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 34,
                            summary: "Upgrade redis client to 4.7".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 31,
                            summary: "Migrate ESLint flat config".to_owned(),
                            status: RecentRunStatus::Failed,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "docs-refresh".to_owned(),
                    name: "Docs refresh".to_owned(),
                    description: "Updates docs pages affected by recent changes".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![N, N, N, N, S, S, S, S, S, F],
                    last_run_caption: "Failed yesterday".to_owned(),
                    last_run_order: 4,
                    now_label: "Idle".to_owned(),
                    now_tone: WorkflowNowTone::Muted,
                    active_runs: 0,
                    needs_you_runs: 0,
                    median_run_label: "7 min".to_owned(),
                    average_cost_cents: Some(46),
                    edited_label: "Nov 10 by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Diff recent API changes".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Update OpenAPI & guides".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Validate docs build".to_owned(),
                            actor: "Shell".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 4,
                            name: "Open pull request".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 37,
                            summary: "Issue #315 · Document webhook retries".to_owned(),
                            status: RecentRunStatus::Failed,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 33,
                            summary: "Issue #308 · Rate-limit error schema".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "release-prep".to_owned(),
                    name: "Release prep".to_owned(),
                    description: "Changelog, version bump, release PR".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::text("version").required()],
                    last_ten_runs: vec![N, N, N, N, N, N, N, S, S, R],
                    last_run_caption: "Last run 4 min ago".to_owned(),
                    last_run_order: 5,
                    now_label: "1 running".to_owned(),
                    now_tone: WorkflowNowTone::Running,
                    active_runs: 1,
                    needs_you_runs: 0,
                    median_run_label: "11 min".to_owned(),
                    average_cost_cents: Some(84),
                    edited_label: "2 days ago by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Gather changes".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Draft changelog".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Loop {
                            title: "Fix until tests pass · max 5".to_owned(),
                            condition_label: "until pass".to_owned(),
                            steps: vec![
                                WorkflowStepPreview {
                                    number: 3,
                                    name: "Bump version & fix tests".to_owned(),
                                    actor: "Codex".to_owned(),
                                },
                                WorkflowStepPreview {
                                    number: 4,
                                    name: "Run release checks".to_owned(),
                                    actor: "Shell".to_owned(),
                                },
                            ],
                        },
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 5,
                            name: "Review gate".to_owned(),
                            actor: "You".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 6,
                            name: "Open pull request".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 42,
                            summary: "Prepare release v2.8.0".to_owned(),
                            status: RecentRunStatus::Running,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 29,
                            summary: "Prepare release v2.7.3".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 24,
                            summary: "Prepare release v2.7.2".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "security-audit".to_owned(),
                    name: "Security audit".to_owned(),
                    description: "Reviews auth code paths and reports findings".to_owned(),
                    is_draft: true,
                    inputs: vec![WorkflowInputSpec::text("scope").with_default("auth and tokens")],
                    last_ten_runs: vec![N, N, N, N, N, N, N, N, N, N],
                    last_run_caption: "Never run".to_owned(),
                    last_run_order: u32::MAX,
                    now_label: "Draft".to_owned(),
                    now_tone: WorkflowNowTone::Muted,
                    active_runs: 0,
                    needs_you_runs: 0,
                    median_run_label: "—".to_owned(),
                    average_cost_cents: None,
                    edited_label: "Yesterday by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Map auth & token paths".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Cross-check findings".to_owned(),
                            actor: "Codex".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Summarize report".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                    ],
                    recent_runs: Vec::new(),
                    origin: None,
                },
            ],
        }
    }

    fn sample_marketing_site() -> Self {
        use RunOutcomeDot::{
            FailedOrStopped as F, NoneYet as N, RunningOrWaiting as R, Succeeded as S,
        };

        Self {
            project_name: "marketing-site".to_owned(),
            running_count: 1,
            next_run_number: 23,
            next_custom_seq: 1,
            workflows: vec![
                WorkflowOverviewEntry {
                    id: "fix-issue".to_owned(),
                    name: "Fix issue".to_owned(),
                    description: "Resolves layout, copy, and link regressions".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![N, N, S, S, S, F, S, S, S, R],
                    last_run_caption: "Last run 11 min ago".to_owned(),
                    last_run_order: 1,
                    now_label: "1 running".to_owned(),
                    now_tone: WorkflowNowTone::Running,
                    active_runs: 1,
                    needs_you_runs: 0,
                    median_run_label: "8 min".to_owned(),
                    average_cost_cents: Some(64),
                    edited_label: "Today by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Inspect page & assets".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Apply fix & build".to_owned(),
                            actor: "Codex".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Open pull request".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                    ],
                    recent_runs: vec![
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 22,
                            summary: "Issue #118 · Pricing tier toggle".to_owned(),
                            status: RecentRunStatus::Running,
                        },
                        WorkflowRecentRun {
                            run_id: String::new(),
                            run_number: 20,
                            summary: "Issue #112 · OG image metadata".to_owned(),
                            status: RecentRunStatus::Done,
                        },
                    ],
                    origin: None,
                },
                WorkflowOverviewEntry {
                    id: "content-update".to_owned(),
                    name: "Content update".to_owned(),
                    description: "Publishes release notes and changelog entries".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    last_ten_runs: vec![N, N, N, N, N, S, S, S, S, S],
                    last_run_caption: "Last run 2 hours ago".to_owned(),
                    last_run_order: 2,
                    now_label: "Idle".to_owned(),
                    now_tone: WorkflowNowTone::Muted,
                    active_runs: 0,
                    needs_you_runs: 0,
                    median_run_label: "5 min".to_owned(),
                    average_cost_cents: Some(32),
                    edited_label: "4 days ago by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Draft MDX updates".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Run link checker".to_owned(),
                            actor: "Shell".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Review gate".to_owned(),
                            actor: "You".to_owned(),
                        }),
                    ],
                    recent_runs: vec![WorkflowRecentRun {
                        run_id: String::new(),
                        run_number: 19,
                        summary: "Issue #109 · Launch blog banner".to_owned(),
                        status: RecentRunStatus::Done,
                    }],
                    origin: None,
                },
            ],
        }
    }

    fn sample_mobile_app() -> Self {
        use RunOutcomeDot::{NoneYet as N, RunningOrWaiting as R, Succeeded as S};

        Self {
            project_name: "mobile-app".to_owned(),
            running_count: 1,
            next_run_number: 19,
            next_custom_seq: 1,
            workflows: vec![
                WorkflowOverviewEntry {
                    id: "fix-issue".to_owned(),
                    name: "Fix issue".to_owned(),
                    description: "Fixes iOS and Android bugs with simulator verification"
                        .to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::issue("issue").required()],
                    origin: None,
                    last_ten_runs: vec![N, N, N, S, S, S, S, S, S, R],
                    last_run_caption: "Last run 8 min ago".to_owned(),
                    last_run_order: 1,
                    now_label: "1 running".to_owned(),
                    now_tone: WorkflowNowTone::Running,
                    active_runs: 1,
                    needs_you_runs: 0,
                    median_run_label: "16 min".to_owned(),
                    average_cost_cents: Some(135),
                    edited_label: "Today by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Read crash log & plan".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Implement fix & run tests".to_owned(),
                            actor: "Codex".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 3,
                            name: "Review gate".to_owned(),
                            actor: "You".to_owned(),
                        }),
                    ],
                    recent_runs: vec![WorkflowRecentRun {
                        run_id: String::new(),
                        run_number: 18,
                        summary: "Issue #84 · Push token refresh".to_owned(),
                        status: RecentRunStatus::Running,
                    }],
                },
                WorkflowOverviewEntry {
                    id: "release-prep".to_owned(),
                    name: "Release prep".to_owned(),
                    description: "Bumps build number, TestFlight notes, and tag".to_owned(),
                    is_draft: false,
                    inputs: vec![WorkflowInputSpec::text("version").required()],
                    last_ten_runs: vec![N, N, N, N, N, N, N, N, S, S],
                    last_run_caption: "Last run 3 days ago".to_owned(),
                    last_run_order: 2,
                    now_label: "Idle".to_owned(),
                    now_tone: WorkflowNowTone::Muted,
                    active_runs: 0,
                    needs_you_runs: 0,
                    median_run_label: "12 min".to_owned(),
                    average_cost_cents: Some(92),
                    edited_label: "Last week by you".to_owned(),
                    step_groups: vec![
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 1,
                            name: "Gather release notes".to_owned(),
                            actor: "Claude".to_owned(),
                        }),
                        WorkflowStepGroup::Single(WorkflowStepPreview {
                            number: 2,
                            name: "Bump build & verify".to_owned(),
                            actor: "Shell".to_owned(),
                        }),
                    ],
                    origin: None,
                    recent_runs: vec![WorkflowRecentRun {
                        run_id: String::new(),
                        run_number: 16,
                        summary: "Prepare TestFlight 1.14.0".to_owned(),
                        status: RecentRunStatus::Done,
                    }],
                },
            ],
        }
    }

    fn sample_generic(project_name: &str) -> Self {
        use RunOutcomeDot::NoneYet as N;

        Self {
            project_name: project_name.to_owned(),
            running_count: 0,
            next_run_number: 1,
            next_custom_seq: 1,
            workflows: vec![WorkflowOverviewEntry {
                id: "fix-issue".to_owned(),
                name: "Fix issue".to_owned(),
                description: "Plans, fixes until tests pass, then opens a PR".to_owned(),
                is_draft: false,
                inputs: vec![WorkflowInputSpec::issue("issue").required()],
                last_ten_runs: vec![N; 10],
                last_run_caption: "Never run".to_owned(),
                last_run_order: u32::MAX,
                now_label: "Idle".to_owned(),
                now_tone: WorkflowNowTone::Muted,
                active_runs: 0,
                needs_you_runs: 0,
                median_run_label: "—".to_owned(),
                average_cost_cents: None,
                edited_label: "Today by you".to_owned(),
                step_groups: vec![
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 1,
                        name: "Read issue & plan".to_owned(),
                        actor: "Claude".to_owned(),
                    }),
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 2,
                        name: "Implement & verify".to_owned(),
                        actor: "Codex".to_owned(),
                    }),
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 3,
                        name: "Open pull request".to_owned(),
                        actor: "Claude".to_owned(),
                    }),
                ],
                recent_runs: Vec::new(),
                origin: None,
            }],
        }
    }

    pub fn header_subtitle(&self) -> String {
        let count = self.workflows.len();
        if count == 0 {
            return format!("{} · No workflows yet", self.project_name);
        }
        let noun = if count == 1 { "workflow" } else { "workflows" };
        format!(
            "{} · {} {} · {} running",
            self.project_name, count, noun, self.running_count
        )
    }

    pub fn default_selected_id(&self) -> Option<String> {
        self.workflows.first().map(|w| w.id.clone())
    }

    pub fn workflow(&self, id: &str) -> Option<&WorkflowOverviewEntry> {
        self.workflows.iter().find(|w| w.id == id)
    }

    pub fn workflow_mut(&mut self, id: &str) -> Option<&mut WorkflowOverviewEntry> {
        self.workflows.iter_mut().find(|w| w.id == id)
    }

    pub fn filtered_and_sorted(
        &self,
        filter: WorkflowsFilter,
        sort: WorkflowsSort,
        query: &str,
    ) -> Vec<WorkflowOverviewEntry> {
        let mut items: Vec<WorkflowOverviewEntry> = self
            .workflows
            .iter()
            .filter(|w| w.matches_filter(filter) && w.matches_query(query))
            .cloned()
            .collect();

        match sort {
            WorkflowsSort::LastRun => {
                items.sort_by_key(|w| w.last_run_order);
            }
            WorkflowsSort::Name => {
                items.sort_by(|a, b| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                });
            }
            WorkflowsSort::Status => {
                items.sort_by_key(|w| (w.status_sort_rank(), w.last_run_order));
            }
            WorkflowsSort::AverageCost => {
                items.sort_by(|a, b| {
                    b.average_cost_cents
                        .unwrap_or(0)
                        .cmp(&a.average_cost_cents.unwrap_or(0))
                        .then_with(|| a.last_run_order.cmp(&b.last_run_order))
                });
            }
        }
        items
    }

    /// Creates a new custom workflow and returns its generated ID.
    pub fn create_workflow(
        &mut self,
        name: &str,
        description: &str,
        as_draft: bool,
    ) -> Result<String, WorkflowsOverviewError> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(WorkflowsOverviewError::EmptyName);
        }
        let trimmed_desc = if description.trim().is_empty() {
            "Custom workflow ready for configuration".to_owned()
        } else {
            description.trim().to_owned()
        };
        let id = self.unique_id(trimmed_name);

        let mut entry = WorkflowOverviewEntry {
            id: id.clone(),
            name: trimmed_name.to_owned(),
            description: trimmed_desc,
            is_draft: as_draft,
            inputs: vec![new_workflow_prompt_input()],
            last_ten_runs: vec![RunOutcomeDot::NoneYet; 10],
            last_run_caption: "Never run".to_owned(),
            last_run_order: u32::MAX,
            now_label: if as_draft {
                "Draft".to_owned()
            } else {
                "Idle".to_owned()
            },
            now_tone: WorkflowNowTone::Muted,
            active_runs: 0,
            needs_you_runs: 0,
            median_run_label: "—".to_owned(),
            average_cost_cents: None,
            edited_label: "Just now by you".to_owned(),
            step_groups: vec![WorkflowStepGroup::Single(WorkflowStepPreview {
                number: 1,
                name: "Analyze task & plan".to_owned(),
                actor: "Claude".to_owned(),
            })],
            recent_runs: Vec::new(),
            origin: None,
        };
        entry.refresh_now_label();
        self.workflows.push(entry);
        Ok(id)
    }

    /// Creates a new draft workflow from one of the starter template cards.
    pub fn create_from_template(&mut self, template: WorkflowTemplateKind) -> String {
        let (base_name, desc, step_groups, inputs) = match template {
            WorkflowTemplateKind::Blank => (
                "Untitled workflow",
                "Start with one step and grow from there",
                vec![WorkflowStepGroup::Single(WorkflowStepPreview {
                    number: 1,
                    name: "Run agent step".to_owned(),
                    actor: "Claude".to_owned(),
                })],
                vec![new_workflow_prompt_input()],
            ),
            WorkflowTemplateKind::FixAnIssue => (
                "Fix an issue",
                "Plan, fix in a loop, review, PR",
                vec![
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 1,
                        name: "Read issue & plan".to_owned(),
                        actor: "Claude".to_owned(),
                    }),
                    WorkflowStepGroup::Loop {
                        title: "Fix until tests pass · max 5".to_owned(),
                        condition_label: "until pass".to_owned(),
                        steps: vec![
                            WorkflowStepPreview {
                                number: 2,
                                name: "Implement fix".to_owned(),
                                actor: "Codex".to_owned(),
                            },
                            WorkflowStepPreview {
                                number: 3,
                                name: "Run tests".to_owned(),
                                actor: "Shell".to_owned(),
                            },
                        ],
                    },
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 4,
                        name: "Review gate".to_owned(),
                        actor: "You".to_owned(),
                    }),
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 5,
                        name: "Open pull request".to_owned(),
                        actor: "Claude".to_owned(),
                    }),
                ],
                vec![
                    WorkflowInputSpec::issue("issue").required(),
                    WorkflowInputSpec::text("test_command").with_default("cargo test --workspace"),
                ],
            ),
            WorkflowTemplateKind::ReviewPullRequest => (
                "Review a pull request",
                "Review the changes read-only and post the findings as a comment after approval.",
                vec![
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 1,
                        name: "Review changes".to_owned(),
                        actor: "Reviewer".to_owned(),
                    }),
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 2,
                        name: "Review findings".to_owned(),
                        actor: "You".to_owned(),
                    }),
                    WorkflowStepGroup::Single(WorkflowStepPreview {
                        number: 3,
                        name: "Post findings".to_owned(),
                        actor: "Issue source".to_owned(),
                    }),
                ],
                vec![
                    WorkflowInputSpec::pull_request("pr").required(),
                    WorkflowInputSpec::text("focus"),
                ],
            ),
        };

        let name = self.unique_display_name(base_name);
        let id = self.unique_id(&name);
        self.workflows.push(WorkflowOverviewEntry {
            id: id.clone(),
            name,
            description: desc.to_owned(),
            is_draft: true,
            inputs,
            last_ten_runs: vec![RunOutcomeDot::NoneYet; 10],
            last_run_caption: "Never run".to_owned(),
            last_run_order: u32::MAX,
            now_label: "Draft".to_owned(),
            now_tone: WorkflowNowTone::Muted,
            active_runs: 0,
            needs_you_runs: 0,
            median_run_label: "—".to_owned(),
            average_cost_cents: None,
            edited_label: "Just now by you".to_owned(),
            step_groups,
            recent_runs: Vec::new(),
            origin: None,
        });
        id
    }

    /// Imports a mocked `.bruk-workflow` file and adds it to this project.
    pub fn import_from_file(&mut self, file_name: &str) -> Result<String, WorkflowsOverviewError> {
        let trimmed = file_name.trim();
        if trimmed.is_empty() {
            return Err(WorkflowsOverviewError::EmptyImportPath);
        }
        let stem = trimmed
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(trimmed)
            .trim_end_matches(".bruk-workflow")
            .trim_end_matches(".yaml")
            .trim_end_matches(".yml");
        let pretty = humanize_slug(if stem.is_empty() {
            "Imported workflow"
        } else {
            stem
        });
        let name = self.unique_display_name(&pretty);
        let id = self.unique_id(&name);

        self.workflows.push(WorkflowOverviewEntry {
            id: id.clone(),
            name,
            description: format!("Imported from {trimmed}"),
            is_draft: true,
            inputs: Vec::new(),
            last_ten_runs: vec![RunOutcomeDot::NoneYet; 10],
            last_run_caption: "Never run".to_owned(),
            last_run_order: u32::MAX,
            now_label: "Draft".to_owned(),
            now_tone: WorkflowNowTone::Muted,
            active_runs: 0,
            needs_you_runs: 0,
            median_run_label: "—".to_owned(),
            average_cost_cents: None,
            edited_label: "Imported just now".to_owned(),
            step_groups: vec![
                WorkflowStepGroup::Single(WorkflowStepPreview {
                    number: 1,
                    name: "Inspect workspace".to_owned(),
                    actor: "Claude".to_owned(),
                }),
                WorkflowStepGroup::Single(WorkflowStepPreview {
                    number: 2,
                    name: "Run verification suite".to_owned(),
                    actor: "Shell".to_owned(),
                }),
                WorkflowStepGroup::Single(WorkflowStepPreview {
                    number: 3,
                    name: "Review gate".to_owned(),
                    actor: "You".to_owned(),
                }),
            ],
            recent_runs: Vec::new(),
            origin: None,
        });
        Ok(id)
    }

    /// Updates a workflow's editable metadata fields inline.
    pub fn update_workflow(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
        is_draft: bool,
    ) -> Result<(), WorkflowsOverviewError> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(WorkflowsOverviewError::EmptyName);
        }
        let Some(entry) = self.workflows.iter_mut().find(|w| w.id == id) else {
            return Err(WorkflowsOverviewError::NotFound(id.to_owned()));
        };
        entry.name = trimmed_name.to_owned();
        if !description.trim().is_empty() {
            entry.description = description.trim().to_owned();
        }
        entry.is_draft = is_draft;
        entry.edited_label = "Just now by you".to_owned();
        entry.refresh_now_label();
        Ok(())
    }

    /// Starts a run of `id` titled `summary` (its name when empty), updating its recent runs,
    /// 10-run strip, and running count. Only Demo Mode's overview, which starts no real runs,
    /// counts runs this way.
    pub fn start_run(&mut self, id: &str, summary: &str) -> Result<u32, WorkflowsOverviewError> {
        let run_number = self.next_run_number;
        let Some(entry) = self.workflows.iter_mut().find(|w| w.id == id) else {
            return Err(WorkflowsOverviewError::NotFound(id.to_owned()));
        };
        self.next_run_number += 1;
        self.running_count += 1;

        let run_summary = if summary.trim().is_empty() {
            entry.name.clone()
        } else {
            summary.trim().to_owned()
        };
        entry.is_draft = false;
        entry.active_runs += 1;
        entry.last_run_caption = "Last run just now".to_owned();
        entry.last_run_order = 0;
        entry.push_run_dot(RunOutcomeDot::RunningOrWaiting);
        entry.recent_runs.insert(
            0,
            WorkflowRecentRun {
                run_id: String::new(),
                run_number,
                summary: run_summary,
                status: RecentRunStatus::Running,
            },
        );
        entry.refresh_now_label();
        Ok(run_number)
    }

    /// Duplicates an existing workflow as a draft copy and returns the copy's ID.
    pub fn duplicate_workflow(&mut self, id: &str) -> Result<String, WorkflowsOverviewError> {
        let Some(source) = self.workflows.iter().find(|w| w.id == id).cloned() else {
            return Err(WorkflowsOverviewError::NotFound(id.to_owned()));
        };
        let copy_name = self.unique_display_name(&format!("{} copy", source.name));
        let copy_id = self.unique_id(&copy_name);
        let mut copy = source;
        copy.id = copy_id.clone();
        copy.name = copy_name;
        copy.is_draft = true;
        copy.last_ten_runs = vec![RunOutcomeDot::NoneYet; 10];
        copy.last_run_caption = "Never run".to_owned();
        copy.last_run_order = u32::MAX;
        copy.active_runs = 0;
        copy.needs_you_runs = 0;
        copy.edited_label = "Just now by you".to_owned();
        copy.recent_runs.clear();
        copy.refresh_now_label();
        self.workflows.push(copy);
        Ok(copy_id)
    }

    /// Toggles draft status for `id`.
    pub fn toggle_draft(&mut self, id: &str) -> Result<bool, WorkflowsOverviewError> {
        let Some(entry) = self.workflows.iter_mut().find(|w| w.id == id) else {
            return Err(WorkflowsOverviewError::NotFound(id.to_owned()));
        };
        entry.is_draft = !entry.is_draft;
        entry.edited_label = "Just now by you".to_owned();
        entry.refresh_now_label();
        Ok(entry.is_draft)
    }

    /// Deletes a workflow from the project overview.
    pub fn delete_workflow(&mut self, id: &str) -> Result<String, WorkflowsOverviewError> {
        let Some(pos) = self.workflows.iter().position(|w| w.id == id) else {
            return Err(WorkflowsOverviewError::NotFound(id.to_owned()));
        };
        let removed = self.workflows.remove(pos);
        if removed.active_runs > 0 {
            self.running_count = self.running_count.saturating_sub(1);
        }
        Ok(removed.name)
    }

    fn unique_display_name(&self, base: &str) -> String {
        if !self
            .workflows
            .iter()
            .any(|w| w.name.eq_ignore_ascii_case(base))
        {
            return base.to_owned();
        }
        let mut idx = 2u32;
        loop {
            let candidate = format!("{base} {idx}");
            if !self
                .workflows
                .iter()
                .any(|w| w.name.eq_ignore_ascii_case(&candidate))
            {
                return candidate;
            }
            idx += 1;
        }
    }

    fn unique_id(&mut self, name: &str) -> String {
        let slug: String = name
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
            .trim_matches('-')
            .to_owned();
        let base = if slug.is_empty() {
            let seq = self.next_custom_seq;
            self.next_custom_seq += 1;
            format!("workflow-{seq}")
        } else {
            slug
        };
        if !self.workflows.iter().any(|w| w.id == base) {
            return base;
        }
        let mut n = 2u32;
        loop {
            let candidate = format!("{base}-{n}");
            if !self.workflows.iter().any(|w| w.id == candidate) {
                return candidate;
            }
            n += 1;
        }
    }
}

fn humanize_slug(raw: &str) -> String {
    let words: Vec<String> = raw
        .split(['-', '_', ' '])
        .filter(|part| !part.is_empty())
        .enumerate()
        .map(|(idx, word)| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) if idx == 0 => {
                    format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                }
                Some(first) => format!("{}{}", first.to_ascii_lowercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        "Imported workflow".to_owned()
    } else {
        words.join(" ")
    }
}

/// The input a workflow created from scratch asks for: what it should do.
pub fn new_workflow_prompt_input() -> WorkflowInputSpec {
    WorkflowInputSpec::text("prompt")
        .required()
        .with_description("What the run should do.")
}

fn workflow_entry_from_def(wf: &WorkflowDef, catalog: &BrukCatalog) -> WorkflowOverviewEntry {
    let mut step_num = 1u32;
    let mut step_groups = Vec::new();
    for node in &wf.nodes {
        match node {
            WorkflowNodeDef::Loop(lp) => {
                let mut inner = Vec::new();
                for child in &lp.steps {
                    inner.push(WorkflowStepPreview {
                        number: step_num,
                        name: child.name().to_owned(),
                        actor: actor_label_for_node(child, catalog),
                    });
                    step_num += 1;
                }
                step_groups.push(WorkflowStepGroup::Loop {
                    title: format!("{} · max {}", lp.name, lp.max_attempts),
                    condition_label: match lp.repeat {
                        crate::workflow_editor::LoopRepeatMode::UntilCheckPasses => {
                            "until pass".to_owned()
                        }
                        crate::workflow_editor::LoopRepeatMode::ForEachItem => {
                            "for each".to_owned()
                        }
                        crate::workflow_editor::LoopRepeatMode::FixedCount => "fixed".to_owned(),
                    },
                    steps: inner,
                });
            }
            WorkflowNodeDef::Branch(branch) => {
                let mut preview = |steps: &[WorkflowNodeDef]| -> Vec<WorkflowStepPreview> {
                    steps
                        .iter()
                        .map(|child| {
                            let step = WorkflowStepPreview {
                                number: step_num,
                                name: child.name().to_owned(),
                                actor: actor_label_for_node(child, catalog),
                            };
                            step_num += 1;
                            step
                        })
                        .collect()
                };
                let mut cases: Vec<WorkflowCasePreview> = branch
                    .cases
                    .iter()
                    .enumerate()
                    .map(|(index, case)| WorkflowCasePreview {
                        label: branch.case_id(index),
                        steps: preview(&case.steps),
                    })
                    .collect();
                if let Some(steps) = &branch.else_steps {
                    cases.push(WorkflowCasePreview {
                        label: crate::definitions::ELSE_CASE.to_owned(),
                        steps: preview(steps),
                    });
                }
                step_groups.push(WorkflowStepGroup::Branch {
                    title: branch.name.clone(),
                    cases,
                });
            }
            WorkflowNodeDef::Parallel(block) => {
                let lanes = block
                    .lanes
                    .iter()
                    .map(|lane| WorkflowCasePreview {
                        label: lane.id.clone(),
                        steps: lane
                            .steps
                            .iter()
                            .map(|child| {
                                let step = WorkflowStepPreview {
                                    number: step_num,
                                    name: child.name().to_owned(),
                                    actor: actor_label_for_node(child, catalog),
                                };
                                step_num += 1;
                                step
                            })
                            .collect(),
                    })
                    .collect();
                step_groups.push(WorkflowStepGroup::Parallel {
                    title: block.name.clone(),
                    lanes,
                });
            }
            other => {
                step_groups.push(WorkflowStepGroup::Single(WorkflowStepPreview {
                    number: step_num,
                    name: other.name().to_owned(),
                    actor: actor_label_for_node(other, catalog),
                }));
                step_num += 1;
            }
        }
    }

    let now_label = if wf.draft {
        "Draft".to_owned()
    } else {
        "Idle".to_owned()
    };

    WorkflowOverviewEntry {
        id: wf.id.clone(),
        name: wf.name.clone(),
        description: wf.description.clone(),
        is_draft: wf.draft,
        inputs: wf.input_specs(),
        last_ten_runs: vec![RunOutcomeDot::NoneYet; 10],
        last_run_caption: "Never run".to_owned(),
        last_run_order: u32::MAX,
        now_label,
        now_tone: WorkflowNowTone::Muted,
        active_runs: 0,
        needs_you_runs: 0,
        median_run_label: "—".to_owned(),
        average_cost_cents: None,
        edited_label: wf
            .origin
            .display_path("workflows", &format!("{}.yaml", wf.id)),
        step_groups,
        recent_runs: Vec::new(),
        origin: Some(wf.origin.clone()),
    }
}

fn actor_label_for_node(node: &WorkflowNodeDef, catalog: &BrukCatalog) -> String {
    match node {
        WorkflowNodeDef::AgentTask(step) => {
            if let Some(agent_ref) = step.agent.as_deref() {
                if let Ok(resolved) = catalog.resolve_agent(agent_ref) {
                    if let Some(provider) = step.provider.as_ref().or(resolved.provider.as_ref()) {
                        return format!("{} · {}", provider.label(), resolved.id);
                    }
                    return format!("Agent · {}", resolved.id);
                }
                return format!("Agent · {agent_ref}");
            }
            step.provider
                .as_ref()
                .map_or_else(|| "Agent".to_owned(), ProviderLabel::label)
        }
        WorkflowNodeDef::ShellCommand(step) => shell_step_actor(&step.command),
        WorkflowNodeDef::ApprovalGate(_) => "You".to_owned(),
        WorkflowNodeDef::Composite(step) => format!("Composite · {}", step.uses),
        WorkflowNodeDef::Loop(_) => "Loop".to_owned(),
        WorkflowNodeDef::Branch(_) => "Branch".to_owned(),
        WorkflowNodeDef::Parallel(_) => "Parallel".to_owned(),
        WorkflowNodeDef::CommentOnIssue(_) | WorkflowNodeDef::SetIssueStatus(_) => {
            "Issue source".to_owned()
        }
        WorkflowNodeDef::Fail(_) => "Fail".to_owned(),
        WorkflowNodeDef::ModuleStep(step) => module_step_actor(&step.uses),
    }
}

/// How a module step's actor reads (`Module · acme.chat/post`).
pub fn module_step_actor(uses: &str) -> String {
    format!("Module · {}", uses.trim())
}

/// How many characters of its command a shell step's actor keeps.
const SHELL_ACTOR_COMMAND_CHARS: usize = 42;

/// How a shell step's actor reads (`Shell · npm test`) wherever it shows: the run view, the
/// workflow editor and the Workflows page. It stays one short line, so a long or multi-line
/// command doesn't stretch a step's card or list row: the command's first line that isn't blank,
/// cut to 42 characters, with an ellipsis when anything was left out, a later line or the rest of
/// a long one. A command with nothing in it reads `Shell`.
pub fn shell_step_actor(command: &str) -> String {
    let mut lines = command
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let Some(first) = lines.next() else {
        return "Shell".to_owned();
    };
    let mut shown: String = first.chars().take(SHELL_ACTOR_COMMAND_CHARS).collect();
    if shown.len() < first.len() || lines.next().is_some() {
        shown.push('…');
    }
    format!("Shell · {shown}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A branch lists on the Workflows page as a group of its own, its steps under each case and
    /// its `else:`, numbered on from the steps before (BRUK-173).
    #[test]
    fn a_branch_lists_its_cases_steps_under_each_case() {
        let workflow = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - { kind: shell_command, id: size, name: Size, command: wc }
  - kind: branch
    id: route
    name: Route
    cases:
      - id: big
        steps:
          - { kind: shell_command, id: split, name: Split, command: split }
      - steps: []
    else:
      - { kind: approval_gate, id: ask, name: Ask }
  - { kind: shell_command, id: after, name: After, command: echo }
",
            crate::definitions::DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let entry = workflow_entry_from_def(&workflow, &BrukCatalog::builtin_only());
        let WorkflowStepGroup::Branch { title, cases } = &entry.step_groups[1] else {
            panic!("a branch group: {:?}", entry.step_groups);
        };
        assert_eq!(title, "Route");
        let listed: Vec<(&str, Vec<(u32, &str)>)> = cases
            .iter()
            .map(|case| {
                (
                    case.label.as_str(),
                    case.steps
                        .iter()
                        .map(|step| (step.number, step.name.as_str()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("big", vec![(2, "Split")]),
                ("case-2", vec![]),
                ("else", vec![(3, "Ask")]),
            ]
        );
        let WorkflowStepGroup::Single(after) = &entry.step_groups[2] else {
            panic!("a step: {:?}", entry.step_groups);
        };
        assert_eq!(after.number, 4);
    }

    #[test]
    fn sample_api_gateway_matches_reference_mockup() {
        let overview = ProjectWorkflowsOverview::sample_api_gateway();
        assert_eq!(
            overview.header_subtitle(),
            "api-gateway · 6 workflows · 2 running"
        );
        assert_eq!(overview.workflows.len(), 6);
        assert_eq!(overview.workflows[0].name, "Fix issue");
        assert_eq!(overview.workflows[0].now_label, "2 active · 1 needs you");
        assert_eq!(overview.workflows[0].last_ten_runs.len(), 10);
        assert_eq!(overview.workflows[0].average_cost_display(), "$1.12");
        assert_eq!(overview.workflows[0].recent_runs.len(), 4);
        assert_eq!(overview.workflows[5].name, "Security audit");
        assert!(overview.workflows[5].is_draft);
        assert_eq!(overview.workflows[5].average_cost_display(), "—");
    }

    #[test]
    fn filter_tabs_and_search_narrow_workflows_accurately() {
        let overview = ProjectWorkflowsOverview::sample_api_gateway();

        assert_eq!(
            overview
                .filtered_and_sorted(WorkflowsFilter::All, WorkflowsSort::LastRun, "")
                .len(),
            6
        );
        assert_eq!(
            overview
                .filtered_and_sorted(WorkflowsFilter::Active, WorkflowsSort::LastRun, "")
                .len(),
            4
        );
        assert_eq!(
            overview
                .filtered_and_sorted(WorkflowsFilter::PicksUpIssues, WorkflowsSort::LastRun, "")
                .len(),
            4
        );
        let drafts =
            overview.filtered_and_sorted(WorkflowsFilter::Drafts, WorkflowsSort::LastRun, "");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].name, "Security audit");

        let searched =
            overview.filtered_and_sorted(WorkflowsFilter::All, WorkflowsSort::LastRun, "changelog");
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].name, "Release prep");
    }

    #[test]
    fn sorting_orders_by_name_status_and_cost() {
        let overview = ProjectWorkflowsOverview::sample_api_gateway();

        let by_name = overview.filtered_and_sorted(WorkflowsFilter::All, WorkflowsSort::Name, "");
        assert_eq!(by_name[0].name, "Dependency upgrade");
        assert_eq!(by_name[5].name, "Triage new issues");

        let by_cost =
            overview.filtered_and_sorted(WorkflowsFilter::All, WorkflowsSort::AverageCost, "");
        assert_eq!(by_cost[0].name, "Dependency upgrade");
        assert_eq!(by_cost[1].name, "Fix issue");
        assert_eq!(by_cost[5].name, "Security audit");
    }

    #[test]
    fn template_import_run_and_duplicate_mutations_work() {
        let mut overview = ProjectWorkflowsOverview::sample_api_gateway();

        let pr_id = overview.create_from_template(WorkflowTemplateKind::ReviewPullRequest);
        assert_eq!(overview.workflows.len(), 7);
        assert_eq!(
            overview.workflow(&pr_id).unwrap().name,
            "Review a pull request"
        );

        let imp_id = overview
            .import_from_file("canary-deploy.bruk-workflow")
            .unwrap();
        assert_eq!(overview.workflow(&imp_id).unwrap().name, "Canary deploy");

        let run_no = overview
            .start_run("fix-issue", "Verify retry jitter")
            .unwrap();
        assert_eq!(run_no, 45);
        assert_eq!(overview.running_count, 3);
        let fix = overview.workflow("fix-issue").unwrap();
        assert_eq!(fix.recent_runs[0].run_number, 45);
        assert_eq!(fix.last_ten_runs[9], RunOutcomeDot::RunningOrWaiting);

        let copy_id = overview.duplicate_workflow("docs-refresh").unwrap();
        assert_eq!(
            overview.workflow(&copy_id).unwrap().name,
            "Docs refresh copy"
        );
        assert!(overview.workflow(&copy_id).unwrap().is_draft);
    }

    /// Intake sends an issue only to a workflow with an input of type `issue` and no other
    /// required input without a default; the table lists each input.
    #[test]
    fn only_workflows_an_issue_can_run_take_issues() {
        let overview = ProjectWorkflowsOverview::sample_api_gateway();
        let fix = overview.workflow("fix-issue").unwrap();
        assert!(fix.takes_issues());
        assert_eq!(fix.starts_from_label(), "Intake or Run…");
        assert_eq!(fix.input_lines(), ["issue · issue · required"]);

        let release = overview.workflow("release-prep").unwrap();
        assert_eq!(
            release.issue_problem().as_deref(),
            Some("it has no input of type issue")
        );
        assert_eq!(release.starts_from_label(), "Run… only");
        assert_eq!(release.input_lines(), ["version · required"]);

        let mut review = release.clone();
        review.inputs = vec![WorkflowInputSpec::pull_request("pr").required()];
        assert_eq!(review.input_lines(), ["pr · pull request · required"]);
        assert_eq!(review.starts_from_label(), "Intake or Run…");
        assert!(!review.takes_issues());

        let needs_more = [
            WorkflowInputSpec::issue("issue"),
            WorkflowInputSpec::text("target").required(),
            WorkflowInputSpec::text("mode")
                .required()
                .with_default("fast"),
        ];
        assert_eq!(
            issue_problem(&needs_more).as_deref(),
            Some("its input 'target' is required and has no default")
        );
        assert_eq!(issue_problem(&needs_more[..1]), None);
        assert_eq!(
            issue_problem(&[needs_more[0].clone(), needs_more[2].clone()]),
            None
        );
    }

    /// A shell step's actor is one short line: its command's first line that isn't blank, cut as
    /// the run view cuts it, with an ellipsis when anything was left out.
    #[test]
    fn a_shell_steps_actor_is_one_short_line_of_its_command() {
        assert_eq!(shell_step_actor("npm test"), "Shell · npm test");
        assert_eq!(shell_step_actor("  cargo test  \n"), "Shell · cargo test");
        assert_eq!(shell_step_actor(""), "Shell");
        assert_eq!(shell_step_actor(" \n\t\n"), "Shell");
        // 42 characters fit; one more is cut, as the run view always cut it.
        let fits = "a".repeat(42);
        assert_eq!(shell_step_actor(&fits), format!("Shell · {fits}"));
        assert_eq!(
            shell_step_actor(&format!("{fits}b")),
            format!("Shell · {fits}…")
        );
        assert_eq!(
            shell_step_actor(
                "cargo fmt --all -- --check && cargo clippy --workspace -- -D warnings"
            ),
            "Shell · cargo fmt --all -- --check && cargo clippy…"
        );
        // A script shows its first line, and says there's more.
        assert_eq!(
            shell_step_actor("\n  set -e\n  npm ci\n  npm test\n"),
            "Shell · set -e…"
        );
        // Characters, not bytes, are counted.
        let wide = "é".repeat(43);
        assert_eq!(
            shell_step_actor(&wide),
            format!("Shell · {}…", "é".repeat(42))
        );
    }

    /// The Workflows page lists a shell step of a long, multi-line command by one short line of it.
    #[test]
    fn the_workflows_page_lists_a_multi_line_shell_command_on_one_short_line() {
        let workflow = WorkflowDef::parse_yaml(
            "wf",
            "id: wf
name: Wf
steps:
  - kind: shell_command
    id: check
    name: Check
    command: |
      cargo fmt --all -- --check
      cargo clippy --workspace --all-targets -- -D warnings
",
            crate::definitions::DefinitionOrigin::BuiltIn,
            "wf.yaml",
        )
        .unwrap();
        let entry = workflow_entry_from_def(&workflow, &BrukCatalog::builtin_only());
        let WorkflowStepGroup::Single(check) = &entry.step_groups[0] else {
            panic!("a step: {:?}", entry.step_groups);
        };
        assert_eq!(check.actor, "Shell · cargo fmt --all -- --check…");
    }
}
