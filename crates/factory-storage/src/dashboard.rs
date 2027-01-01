//! Dashboard analytics, telemetry snapshots, inbox items, and machine status models.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeDelta, TimeZone};
use serde::{Deserialize, Serialize};

pub use factory_types::ProjectColor;

use factory_github::work_queue::{MergeHistory, is_ad_hoc_number};
use factory_types::model::{Project, ProjectId};
use factory_types::{AgentProviderId, ProviderLabel, WorkKey, micros_to_cents};
use factory_workflows::workflow_run::RunExecutionState;

use crate::storage::requests::{Request, Resolution};
use crate::storage::{
    ChatUsageRecord, DeletedRunUsage, PersistedWorkflowRun, RequestHistory, WorkflowRunSummary,
};

/// Time bucket granularity for the dashboard overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DashboardGranularity {
    #[default]
    Week,
    Month,
}

impl DashboardGranularity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Week => "Week",
            Self::Month => "Month",
        }
    }
}

/// Query parameters controlling what the dashboard displays.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DashboardQuery {
    pub granularity: DashboardGranularity,
    /// Relative period offset where `0` is the default primary window (`Last week` / `November 2026`).
    pub period_offset: i32,
    /// Optional project name filter (`None` means `All projects`).
    pub project_filter: Option<String>,
}

/// One project's token contribution in a time bucket or summary breakdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTokens {
    pub project_name: String,
    pub color: ProjectColor,
    pub tokens: u64,
    pub share_pct: u8,
}

/// Stacked bar column for one day (Week view) or one week (Month view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBucket {
    pub label: String,
    pub segments: Vec<ProjectTokens>,
    pub total_tokens: u64,
}

/// Aggregated token usage for an LLM provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub provider_name: String,
    pub tokens: u64,
}

/// How much of the selected projects' PR history the tracker supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MergeCoverage {
    #[default]
    Unavailable,
    Partial,
    Recorded,
}

impl MergeCoverage {
    pub fn display(self, count: u32) -> String {
        match (self, count) {
            (Self::Recorded, _) => count.to_string(),
            (_, 0) => "—".into(),
            _ => format!("{count}+"),
        }
    }
}

/// Per-project activity row shown in "Projects worked on".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectActivityRow {
    pub project_name: String,
    pub source: String,
    pub color: ProjectColor,
    pub work_items_processed: u32,
    pub prs_merged: u32,
    #[serde(default)]
    pub merge_coverage: MergeCoverage,
    #[serde(default)]
    pub wait_metrics: WaitMetrics,
    pub runs: u32,
    pub succeeded: u32,
    pub failed: u32,
    /// What the project's runs and chats reported costing.
    pub est_cost_cents: u64,
    /// Some of `est_cost_cents` is an agent's own figure at list prices rather than billed.
    #[serde(default)]
    pub cost_is_estimate: bool,
    /// Chats with recorded usage (their tokens and cost are in the project's totals).
    #[serde(default)]
    pub chats: u32,
}

impl ProjectActivityRow {
    pub fn success_rate_pct(&self) -> u8 {
        if self.runs == 0 {
            0
        } else {
            ((self.succeeded as f64 / self.runs as f64) * 100.0).round() as u8
        }
    }
}

/// One entry in the "Highest token runs & chats" card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighTokenRun {
    /// The run or chat to open. Samples and deleted chats have no destination.
    #[serde(default)]
    pub id: Option<String>,
    pub rank: u8,
    pub title: String,
    pub project_name: String,
    pub subtitle: String,
    pub tokens: u64,
    /// What the run or chat reported costing.
    pub est_cost_cents: u64,
    /// Some of `est_cost_cents` is an agent's own figure at list prices rather than billed.
    #[serde(default)]
    pub cost_is_estimate: bool,
    pub duration_minutes: u32,
    pub outcome_note: String,
    /// A chat rather than a workflow run (`duration_minutes` is unknown).
    #[serde(default)]
    pub is_chat: bool,
}

/// Summary of human-in-the-loop response latency and wait impact.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitMetrics {
    pub median_answer_minutes: u32,
    pub longest_wait_minutes: u32,
    pub total_waiting_tenths_hours: u32,
    pub requests_answered: u32,
    pub permissions: u32,
    pub questions: u32,
    pub reviews: u32,
    pub timed_out: u32,
    /// No recorded answer or timeout, including withdrawn requests.
    #[serde(default)]
    pub unanswered: u32,
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub measured_answers: u32,
    #[serde(default)]
    pub measured_waits: u32,
}

impl WaitMetrics {
    fn has_requests(&self) -> bool {
        self.requests_answered > 0 || self.unanswered > 0 || self.timed_out > 0
    }

    pub fn summary_sentence(&self) -> String {
        if !self.has_requests() {
            return if self.incomplete {
                "Request history is incomplete for this selection.".into()
            } else {
                "No workflow requests recorded in this period.".into()
            };
        }
        let mut parts = Vec::new();
        if self.requests_answered > 0 {
            let count =
                |n: u32, label: &str| format!("{n} {label}{}", if n == 1 { "" } else { "s" });
            parts.push(format!(
                "{} answered",
                count(self.requests_answered, "request")
            ));
            for (n, label) in [
                (self.permissions, "permission"),
                (self.questions, "question"),
                (self.reviews, "review"),
            ] {
                if n > 0 {
                    parts.push(count(n, label));
                }
            }
        }
        if self.unanswered > 0 {
            parts.push(format!("{} unanswered", self.unanswered));
        }
        if self.timed_out > 0 {
            parts.push(format!("{} timed out", self.timed_out));
        }
        if self.incomplete {
            parts.push("Incomplete request history".into());
        }
        parts.join(" · ")
    }
}

/// Actionable callout shown in the "Worth a look" card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DashboardInsight {
    #[serde(default)]
    pub run_id: Option<String>,
    pub headline: String,
    pub detail: String,
    pub project_name: Option<String>,
}

/// Category of an operator request waiting in the Inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxRequestKind {
    Permission,
    Question,
    Review,
}

impl InboxRequestKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Permission => "Permission",
            Self::Question => "Question",
            Self::Review => "Review",
        }
    }
}

/// An actionable agent request surfaced in the Inbox view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: u64,
    pub kind: InboxRequestKind,
    pub project_name: String,
    pub run_label: String,
    pub title: String,
    pub detail: String,
    pub waiting_minutes: u32,
    pub resolved: bool,
}

/// Connection status for a worker machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineStatus {
    Connected,
    Disconnected,
}

impl MachineStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Disconnected => "Disconnected",
        }
    }
}

/// A local or remote compute host executing factory agent runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineNode {
    pub id: u64,
    pub name: String,
    pub spec: String,
    pub active_runs: u32,
    pub max_slots: u32,
    pub status: MachineStatus,
    pub last_seen: String,
}

/// What the Dashboard's footnote says of what was billed when costs are shown.
const BILLED_NOTE: &str =
    "Billed leaves out the costs agents worked out at API rates themselves, which are marked ~.";

/// What the Dashboard says when some runs or chats reported no cost for their tokens.
pub const COVERAGE_NOTE: &str = "Costs cover only the runs and chats whose agents reported one.";

/// Complete, view-ready snapshot of the Dashboard for a given query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardSnapshot {
    pub period_label: String,
    pub date_range_label: String,
    pub filter_label: String,
    pub can_step_prev: bool,
    pub can_step_next: bool,
    pub work_items_processed: u32,
    pub work_items_delta_text: String,
    pub prs_merged: u32,
    pub merge_coverage: MergeCoverage,
    pub prs_delta_text: String,
    pub total_runs: u32,
    pub succeeded_runs: u32,
    pub failed_runs: u32,
    pub total_tokens: u64,
    pub tokens_delta_text: String,
    /// What the period's runs and chats reported costing, agents' own estimates included.
    pub est_cost_cents: u64,
    /// The part of `est_cost_cents` that was billed, without agents' own estimates.
    pub billed_cost_cents: u64,
    /// Some of the period's runs or chat turns used tokens without reporting a cost, so the
    /// costs cover only the others: Bruk keeps no price list to fill them in.
    pub cost_unreported: bool,
    pub working_time_tenths_hours: u32,
    pub chart_max_tokens: u64,
    pub buckets: Vec<TokenBucket>,
    pub project_tokens: Vec<ProjectTokens>,
    pub providers: Vec<ProviderUsage>,
    pub provider_footnote: String,
    pub project_rows: Vec<ProjectActivityRow>,
    pub highest_token_runs: Vec<HighTokenRun>,
    pub wait_metrics: WaitMetrics,
    pub insights: Vec<DashboardInsight>,
}

impl DashboardSnapshot {
    /// True when the workspace has no recorded projects, runs, or token usage yet.
    pub fn is_empty(&self) -> bool {
        self.project_rows.is_empty() && !self.has_activity()
    }

    /// True when any runs, tokens, processed work items, or merged PRs have been recorded in this snapshot.
    pub fn has_activity(&self) -> bool {
        self.total_runs > 0
            || self.total_tokens > 0
            || self.work_items_processed > 0
            || self.prs_merged > 0
            || self.wait_metrics.has_requests()
    }
}

/// Internal per-period dataset record.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PeriodData {
    offset: i32,
    period_label: String,
    date_range_label: String,
    work_items_delta_prev: i32,
    prs_delta_prev: i32,
    /// A repository can be tracked in several projects. Count it once across them.
    distinct_merges: Option<u32>,
    /// `None` when the period before used no tokens but this one did.
    tokens_delta_pct: Option<i32>,
    billed_cost_cents: u64,
    /// Some of the period's runs or chat turns reported no cost for their tokens.
    cost_unreported: bool,
    working_time_tenths_hours: u32,
    chart_max_tokens: u64,
    buckets: Vec<(String, Vec<(String, u64)>)>,
    providers: Vec<ProviderUsage>,
    project_rows: Vec<ProjectActivityRow>,
    /// Every run and chat of the period, most tokens first: the Dashboard shows the top five of
    /// those its project filter keeps.
    highest_token_runs: Vec<HighTokenRun>,
    wait_metrics: WaitMetrics,
    insights: Vec<DashboardInsight>,
    /// What each project used, for a live period. The sample has no such breakdown, so a
    /// project filter scales its period by the project's share of the tokens instead.
    per_project: Option<BTreeMap<String, ProjectUsage>>,
}

/// What one project used in a live period, beyond its row: for the Dashboard filtered to it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ProjectUsage {
    billed_cost_micros: u64,
    /// Some of the project's runs or chat turns reported no cost for their tokens.
    cost_unreported: bool,
    duration_ms: u64,
    /// Tokens by provider.
    providers: BTreeMap<String, u64>,
}

/// Multi-period telemetry store powering the Dashboard landing screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashboardDataset {
    weekly: Vec<PeriodData>,
    monthly: Vec<PeriodData>,
    /// The day a live dataset's periods were worked out on (`None` for the sample and an empty
    /// dataset, which have no calendar to fall behind).
    built_on: Option<NaiveDate>,
    /// None only for the sample, where every figure is supplied.
    merge_coverage: Option<BTreeMap<String, MergeCoverage>>,
}

impl Default for DashboardDataset {
    fn default() -> Self {
        Self::empty()
    }
}

impl DashboardDataset {
    /// Creates an empty dataset with no mocked telemetry or historical sample periods.
    pub fn empty() -> Self {
        Self {
            weekly: vec![PeriodData {
                offset: 0,
                period_label: "This week".to_owned(),
                date_range_label: "No activity yet".to_owned(),
                work_items_delta_prev: 0,
                prs_delta_prev: 0,
                distinct_merges: None,
                tokens_delta_pct: Some(0),
                billed_cost_cents: 0,
                cost_unreported: false,
                working_time_tenths_hours: 0,
                chart_max_tokens: 0,
                buckets: Vec::new(),
                providers: Vec::new(),
                project_rows: Vec::new(),
                highest_token_runs: Vec::new(),
                wait_metrics: WaitMetrics::default(),
                insights: Vec::new(),
                per_project: None,
            }],
            monthly: vec![PeriodData {
                offset: 0,
                period_label: "This month".to_owned(),
                date_range_label: "No activity yet".to_owned(),
                work_items_delta_prev: 0,
                prs_delta_prev: 0,
                distinct_merges: None,
                tokens_delta_pct: Some(0),
                billed_cost_cents: 0,
                cost_unreported: false,
                working_time_tenths_hours: 0,
                chart_max_tokens: 0,
                buckets: Vec::new(),
                providers: Vec::new(),
                project_rows: Vec::new(),
                highest_token_runs: Vec::new(),
                wait_metrics: WaitMetrics::default(),
                insights: Vec::new(),
                per_project: None,
            }],
            built_on: None,
            merge_coverage: Some(BTreeMap::new()),
        }
    }

    /// Aggregates real persisted workflow runs into live Dashboard telemetry.
    pub fn from_persisted_runs(runs: &[PersistedWorkflowRun]) -> Self {
        let runs: Vec<WorkflowRunSummary> =
            runs.iter().map(PersistedWorkflowRun::to_summary).collect();
        Self::from_usage(&runs, &[])
    }

    /// Aggregates persisted workflow runs and chat usage into live Dashboard telemetry, a week
    /// or a month at a time by the local calendar: every token and cent the agents used, whether
    /// a workflow or a chat spent it.
    pub fn from_usage(runs: &[WorkflowRunSummary], chats: &[ChatUsageRecord]) -> Self {
        Self::from_usage_at(runs, chats, &Local::now())
    }

    /// [`DashboardDataset::from_usage`] as of `now`, by the calendar of `now`'s time zone. A run
    /// counts in the week and the month it started in, a chat turn in those it was recorded in,
    /// and anything stamped after `now` in the current ones. The periods go back to the oldest
    /// record's, with offset `0` the current week or month.
    pub fn from_usage_at<Tz: TimeZone>(
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        now: &DateTime<Tz>,
    ) -> Self {
        Self::from_records_at(
            runs,
            chats,
            &RequestHistory::default(),
            &BTreeMap::new(),
            now,
        )
    }

    pub fn from_records(
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        requests: &RequestHistory,
        merges: &BTreeMap<String, MergeHistory>,
    ) -> Self {
        Self::from_records_at(runs, chats, requests, merges, &Local::now())
    }

    /// Attribute each request to the date it was made, even when the run started
    /// earlier or the answer arrives later. PRs belong to the tracker's merge date.
    pub fn from_records_at<Tz: TimeZone>(
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        requests: &RequestHistory,
        merges: &BTreeMap<String, MergeHistory>,
        now: &DateTime<Tz>,
    ) -> Self {
        Self::including_deleted_at(runs, chats, requests, merges, &[], now)
    }

    /// Deleted runs contribute usage in their original period, without
    /// appearing in history, performance data or links to individual runs.
    pub fn including_deleted(
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        requests: &RequestHistory,
        merges: &BTreeMap<String, MergeHistory>,
        deleted: &[DeletedRunUsage],
    ) -> Self {
        Self::including_deleted_at(runs, chats, requests, merges, deleted, &Local::now())
    }

    fn including_deleted_at<Tz: TimeZone>(
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        requests: &RequestHistory,
        merges: &BTreeMap<String, MergeHistory>,
        deleted: &[DeletedRunUsage],
        now: &DateTime<Tz>,
    ) -> Self {
        let today = now.date_naive();
        let zone = now.timezone();
        let day = |at: i64| {
            zone.timestamp_opt(at, 0)
                .earliest()
                .map_or(today, |time| time.date_naive().min(today))
        };
        let mut records = Vec::new();
        for run in runs {
            let history = requests.runs.get(&(run.project_id, run.id.clone()));
            let incomplete = history.is_none_or(|h| {
                h.incomplete || !h.started || (run.status.is_terminal() && !h.finished)
            });
            records.push((day(run.started_at), Activity::Run(run, incomplete)));
            if let Some(history) = history {
                for ((kind, _), request) in &history.requests {
                    records.push((
                        day(request.at_ms / 1000),
                        Activity::Request(&run.project_name, *kind, request, incomplete),
                    ));
                }
            }
        }
        for usage in deleted {
            records.push((day(usage.started_at), Activity::Deleted(usage)));
        }
        for chat in chats {
            records.push((day(chat.recorded_at), Activity::Chat(chat)));
        }
        let mut coverage = BTreeMap::new();
        let mut confirmed = BTreeMap::new();
        for (name, history) in merges {
            let status = if history.is_empty() {
                MergeCoverage::Unavailable
            } else if history.complete() {
                MergeCoverage::Recorded
            } else {
                MergeCoverage::Partial
            };
            coverage.insert(name.clone(), status);
            for (repo, pulls) in &history.confirmed {
                for (&number, &at) in pulls {
                    let (date, projects) =
                        confirmed.entry((repo, number)).or_insert((at, Vec::new()));
                    *date = (*date).min(at);
                    projects.push(name.as_str());
                }
            }
        }
        for (at, projects) in confirmed.into_values() {
            records.push((day(at), Activity::Merge(projects)));
        }
        if records.is_empty() && coverage.values().all(|c| *c == MergeCoverage::Unavailable) {
            return Self::empty();
        }
        let periods = |granularity| LiveCalendar { granularity, today }.periods(&records);
        Self {
            weekly: periods(DashboardGranularity::Week),
            monthly: periods(DashboardGranularity::Month),
            built_on: Some(today),
            merge_coverage: Some(coverage),
        }
    }

    /// A live dataset built on an earlier day than today, whose weeks and months may no longer
    /// be the calendar's, so it needs building again before it's shown.
    pub fn is_out_of_date(&self) -> bool {
        self.is_out_of_date_on(Local::now().date_naive())
    }

    /// [`DashboardDataset::is_out_of_date`] when it's `today`: a live dataset built on any
    /// other day is.
    pub fn is_out_of_date_on(&self, today: NaiveDate) -> bool {
        self.built_on.is_some_and(|day| day != today)
    }

    /// The oldest and newest period offsets `granularity` has, to step between.
    pub fn period_offsets(&self, granularity: DashboardGranularity) -> (i32, i32) {
        let periods = match granularity {
            DashboardGranularity::Week => &self.weekly,
            DashboardGranularity::Month => &self.monthly,
        };
        let offsets = periods.iter().map(|period| period.offset);
        (
            offsets.clone().min().unwrap_or(0),
            offsets.max().unwrap_or(0),
        )
    }

    /// Creates a rich multi-period dataset matching the reference dashboard layout.
    pub fn sample() -> Self {
        Self {
            weekly: vec![
                Self::week_minus_two(),
                Self::week_minus_one(),
                Self::last_week_primary(),
                Self::this_week_in_progress(),
            ],
            monthly: vec![Self::month_october(), Self::month_november()],
            merge_coverage: None,
            built_on: None,
        }
    }

    /// Sample starter projects shown when the user has not yet registered repositories in SQLite.
    pub fn sample_projects() -> Vec<Project> {
        vec![
            Project {
                id: 1,
                name: "api-gateway".to_owned(),
                root_path: "~/src/api-gateway".into(),
                default_branch: "main".to_owned(),
                description: "Edge routing, auth middleware, and rate limiting service (GitHub)"
                    .to_owned(),
            },
            Project {
                id: 2,
                name: "marketing-site".to_owned(),
                root_path: "~/src/marketing-site".into(),
                default_branch: "main".to_owned(),
                description: "Public site, pricing pages, and product documentation (itsaplan)"
                    .to_owned(),
            },
            Project {
                id: 3,
                name: "mobile-app".to_owned(),
                root_path: "~/src/mobile-app".into(),
                default_branch: "main".to_owned(),
                description: "React Native iOS and Android client (GitHub)".to_owned(),
            },
        ]
    }

    /// Sample pending Inbox requests matching the `4` badge in the sidebar.
    pub fn sample_inbox() -> Vec<InboxItem> {
        vec![
            InboxItem {
                id: 1,
                kind: InboxRequestKind::Review,
                project_name: "marketing-site".to_owned(),
                run_label: "Docs refresh · run #10".to_owned(),
                title: "Approve updated pricing tier comparison table".to_owned(),
                detail: "Agent refreshed 14 docs pages and paused at the human review gate before opening PR #88.".to_owned(),
                waiting_minutes: 18,
                resolved: false,
            },
            InboxItem {
                id: 2,
                kind: InboxRequestKind::Permission,
                project_name: "api-gateway".to_owned(),
                run_label: "Fix issue · run #37".to_owned(),
                title: "Run integration test suite against staging Redis".to_owned(),
                detail: "Requests permission to execute `cargo test --test rate_limit_cluster` with staging credentials.".to_owned(),
                waiting_minutes: 9,
                resolved: false,
            },
            InboxItem {
                id: 3,
                kind: InboxRequestKind::Question,
                project_name: "mobile-app".to_owned(),
                run_label: "Dependency upgrade · run #7".to_owned(),
                title: "Keep legacy Reanimated 2 worklet shim for Android 11?".to_owned(),
                detail: "Dropping the shim removes 420 LOC and resolves the Metro bundler warning. Auto-decides in 25 min.".to_owned(),
                waiting_minutes: 34,
                resolved: false,
            },
            InboxItem {
                id: 4,
                kind: InboxRequestKind::Review,
                project_name: "api-gateway".to_owned(),
                run_label: "Issue #329 · run #38".to_owned(),
                title: "Review header normalization fallback behavior".to_owned(),
                detail: "Preserves mixed-case custom X-Forwarded-* headers while canonicalizing RFC 9110 standard headers.".to_owned(),
                waiting_minutes: 5,
                resolved: false,
            },
        ]
    }

    /// Sample worker machines matching the `1 disconnected` sidebar status.
    pub fn sample_machines() -> Vec<MachineNode> {
        vec![
            MachineNode {
                id: 1,
                name: "mac-studio-local".to_owned(),
                spec: "Apple M4 Max · 64 GB RAM · macOS 15".to_owned(),
                active_runs: 2,
                max_slots: 3,
                status: MachineStatus::Connected,
                last_seen: "Active now".to_owned(),
            },
            MachineNode {
                id: 2,
                name: "builder-us-east-01".to_owned(),
                spec: "16 vCPU · 32 GB RAM · Ubuntu 24.04".to_owned(),
                active_runs: 1,
                max_slots: 4,
                status: MachineStatus::Connected,
                last_seen: "Heartbeat 4s ago".to_owned(),
            },
            MachineNode {
                id: 3,
                name: "runner-arm64-02".to_owned(),
                spec: "8 vCPU · 16 GB RAM · Ubuntu 24.04".to_owned(),
                active_runs: 0,
                max_slots: 2,
                status: MachineStatus::Disconnected,
                last_seen: "Disconnected 42 min ago".to_owned(),
            },
        ]
    }

    /// Lists all distinct project names available for filtering on the dashboard.
    pub fn available_project_names(&self, extra_projects: &[Project]) -> Vec<String> {
        let mut names = Vec::new();
        for period in &self.weekly {
            for row in &period.project_rows {
                if !names.contains(&row.project_name) {
                    names.push(row.project_name.clone());
                }
            }
        }
        for project in extra_projects {
            if !names.contains(&project.name) {
                names.push(project.name.clone());
            }
        }
        names
    }

    /// Computes a view-ready [`DashboardSnapshot`] for `query`, listing every registered project
    /// in the current period whether or not it has done anything yet.
    pub fn snapshot(
        &self,
        query: &DashboardQuery,
        tracked_projects: &[Project],
    ) -> DashboardSnapshot {
        let periods = match query.granularity {
            DashboardGranularity::Week => &self.weekly,
            DashboardGranularity::Month => &self.monthly,
        };

        let index = periods
            .iter()
            .position(|p| p.offset == query.period_offset)
            .unwrap_or_else(|| periods.iter().position(|p| p.offset == 0).unwrap_or(0));
        let period = &periods[index];
        let can_step_prev = index > 0;
        let can_step_next = index + 1 < periods.len();

        let filter = query.project_filter.as_deref();
        let filter_label = filter.unwrap_or("All projects").to_owned();

        // Build project rows, adding tracked projects with nothing recorded to the primary period.
        let mut rows: Vec<ProjectActivityRow> = period.project_rows.clone();
        if period.offset == 0 {
            for project in tracked_projects {
                if !rows.iter().any(|r| r.project_name == project.name) {
                    rows.push(ProjectActivityRow {
                        project_name: project.name.clone(),
                        source: "Local".to_owned(),
                        color: ProjectColor::for_project_name(&project.name),
                        work_items_processed: 0,
                        prs_merged: 0,
                        merge_coverage: MergeCoverage::Recorded,
                        wait_metrics: WaitMetrics::default(),
                        runs: 0,
                        succeeded: 0,
                        failed: 0,
                        est_cost_cents: 0,
                        cost_is_estimate: false,
                        chats: 0,
                    });
                }
            }
        }

        if let Some(target) = filter {
            rows.retain(|r| r.project_name == target);
        }

        // Compute per-bucket stacked bar data.
        let mut totals_by_project: BTreeMap<String, u64> = BTreeMap::new();
        let mut project_order: Vec<String> = Vec::new();
        for row in &rows {
            project_order.push(row.project_name.clone());
            totals_by_project
                .entry(row.project_name.clone())
                .or_insert(0);
        }

        let buckets: Vec<TokenBucket> = period
            .buckets
            .iter()
            .map(|(label, segs)| {
                let filtered_segs: Vec<ProjectTokens> = segs
                    .iter()
                    .filter(|(name, _)| filter.is_none_or(|f| f == name))
                    .map(|(name, tokens)| {
                        *totals_by_project.entry(name.clone()).or_insert(0) += *tokens;
                        if !project_order.contains(name) {
                            project_order.push(name.clone());
                        }
                        ProjectTokens {
                            project_name: name.clone(),
                            color: ProjectColor::for_project_name(name),
                            tokens: *tokens,
                            share_pct: 0,
                        }
                    })
                    .collect();
                let total_tokens = filtered_segs.iter().map(|s| s.tokens).sum();
                TokenBucket {
                    label: label.clone(),
                    segments: filtered_segs,
                    total_tokens,
                }
            })
            .collect();

        let total_tokens: u64 = buckets.iter().map(|b| b.total_tokens).sum();
        let period_all_tokens: u64 = period
            .buckets
            .iter()
            .flat_map(|(_, segs)| segs.iter().map(|(_, t)| *t))
            .sum();

        let project_tokens: Vec<ProjectTokens> = project_order
            .iter()
            .filter_map(|name| {
                let tokens = totals_by_project.get(name).copied().unwrap_or(0);
                if filter.is_none() && tokens == 0 {
                    return None;
                }
                let share_pct = if total_tokens == 0 {
                    0
                } else {
                    ((tokens as f64 / total_tokens as f64) * 100.0).round() as u8
                };
                Some(ProjectTokens {
                    project_name: name.clone(),
                    color: ProjectColor::for_project_name(name),
                    tokens,
                    share_pct,
                })
            })
            .collect();

        let share_ratio = if period_all_tokens == 0 {
            0.0
        } else {
            total_tokens as f64 / period_all_tokens as f64
        };
        // A live period knows what the filtered project itself used; the sample can only scale
        // its whole period by the project's share of the tokens.
        let project_usage = match (filter, &period.per_project) {
            (Some(name), Some(projects)) => Some(projects.get(name).cloned().unwrap_or_default()),
            _ => None,
        };
        let scaled = |value: f64| (value * share_ratio).round();

        let providers: Vec<ProviderUsage> = match &project_usage {
            Some(usage) => usage
                .providers
                .iter()
                .map(|(name, tokens)| ProviderUsage {
                    provider_name: name.clone(),
                    tokens: *tokens,
                })
                .collect(),
            None => period
                .providers
                .iter()
                .map(|p| ProviderUsage {
                    provider_name: p.provider_name.clone(),
                    tokens: if filter.is_some() {
                        scaled(p.tokens as f64) as u64
                    } else {
                        p.tokens
                    },
                })
                .collect(),
        };

        let work_items_processed: u32 = rows.iter().map(|r| r.work_items_processed).sum();
        let prs_merged = match (filter, period.distinct_merges) {
            (None, Some(count)) => count,
            _ => rows.iter().map(|r| r.prs_merged).sum(),
        };
        let coverage = |name: &str| match &self.merge_coverage {
            None => MergeCoverage::Recorded,
            Some(projects) => projects.get(name).copied().unwrap_or_default(),
        };
        for row in &mut rows {
            row.merge_coverage = coverage(&row.project_name);
        }
        let merge_coverage = match (filter, &self.merge_coverage) {
            (Some(name), _) => coverage(name),
            (_, None) => MergeCoverage::Recorded,
            (_, Some(projects)) => {
                let mut observed = false;
                let mut missing = false;
                for value in projects
                    .values()
                    .copied()
                    .chain(tracked_projects.iter().map(|p| coverage(&p.name)))
                {
                    observed |= value != MergeCoverage::Unavailable;
                    missing |= value != MergeCoverage::Recorded;
                }
                if !observed {
                    MergeCoverage::Unavailable
                } else if missing {
                    MergeCoverage::Partial
                } else {
                    MergeCoverage::Recorded
                }
            }
        };
        let total_runs: u32 = rows.iter().map(|r| r.runs).sum();
        let succeeded_runs: u32 = rows.iter().map(|r| r.succeeded).sum();
        let failed_runs: u32 = rows.iter().map(|r| r.failed).sum();
        let est_cost_cents: u64 = rows.iter().map(|r| r.est_cost_cents).sum();
        let (billed_cost_cents, working_time_tenths_hours) = match &project_usage {
            Some(usage) => (
                micros_to_cents(usage.billed_cost_micros),
                tenths_of_hours(usage.duration_ms),
            ),
            None if filter.is_some() => (
                scaled(period.billed_cost_cents as f64) as u64,
                scaled(period.working_time_tenths_hours as f64) as u32,
            ),
            None => (period.billed_cost_cents, period.working_time_tenths_hours),
        };
        let cost_unreported = project_usage
            .as_ref()
            .map_or(period.cost_unreported, |usage| usage.cost_unreported);

        let period_unit = match query.granularity {
            DashboardGranularity::Week => "week",
            DashboardGranularity::Month => "month",
        };

        let has_baseline_data =
            !period.buckets.is_empty() || !period.project_rows.is_empty() || period_all_tokens > 0;

        let work_items_delta_text = if filter.is_some() {
            format!("In {filter_label}")
        } else if !has_baseline_data && work_items_processed == 0 {
            "No activity yet".to_owned()
        } else {
            format_count_delta(period.work_items_delta_prev, period_unit)
        };
        let prs_delta_text = if merge_coverage == MergeCoverage::Unavailable {
            "No PR sync history".to_owned()
        } else if merge_coverage == MergeCoverage::Partial {
            "Partial PR history".to_owned()
        } else if filter.is_some() {
            format!("In {filter_label}")
        } else if !has_baseline_data && prs_merged == 0 {
            "No activity yet".to_owned()
        } else {
            format_count_delta(period.prs_delta_prev, period_unit)
        };
        let tokens_delta_text = if filter.is_some() {
            format!(
                "{}% of workspace total",
                (share_ratio * 100.0).round() as u32
            )
        } else if !has_baseline_data && total_tokens == 0 {
            "No token usage yet".to_owned()
        } else {
            format_pct_delta(period.tokens_delta_pct, period_unit)
        };

        let provider_footnote = if providers.is_empty() && billed_cost_cents == 0 {
            "No provider usage recorded yet.".to_owned()
        } else if cost_unreported {
            format!("{BILLED_NOTE} {COVERAGE_NOTE}")
        } else {
            BILLED_NOTE.to_owned()
        };

        let highest_token_runs: Vec<HighTokenRun> = period
            .highest_token_runs
            .iter()
            .filter(|run| filter.is_none_or(|f| f == run.project_name))
            .take(5)
            .enumerate()
            .map(|(idx, run)| {
                let mut cloned = run.clone();
                cloned.rank = (idx + 1) as u8;
                cloned
            })
            .collect();

        let wait_metrics = if filter.is_some() && period.per_project.is_some() {
            rows.first()
                .map(|row| row.wait_metrics.clone())
                .unwrap_or_default()
        } else if filter.is_some() {
            let scaled_answered =
                ((period.wait_metrics.requests_answered as f64) * share_ratio).round() as u32;
            let scaled_perms =
                ((period.wait_metrics.permissions as f64) * share_ratio).round() as u32;
            let scaled_questions =
                ((period.wait_metrics.questions as f64) * share_ratio).round() as u32;
            let scaled_reviews = scaled_answered
                .saturating_sub(scaled_perms)
                .saturating_sub(scaled_questions);
            WaitMetrics {
                median_answer_minutes: period.wait_metrics.median_answer_minutes,
                longest_wait_minutes: ((period.wait_metrics.longest_wait_minutes as f64)
                    * share_ratio.max(0.35))
                .round() as u32,
                total_waiting_tenths_hours: ((period.wait_metrics.total_waiting_tenths_hours
                    as f64)
                    * share_ratio)
                    .round() as u32,
                requests_answered: scaled_answered,
                measured_answers: scaled_answered,
                measured_waits: scaled_answered,
                unanswered: 0,
                incomplete: false,
                permissions: scaled_perms,
                questions: scaled_questions,
                reviews: scaled_reviews,
                timed_out: ((period.wait_metrics.timed_out as f64) * share_ratio).round() as u32,
            }
        } else {
            period.wait_metrics.clone()
        };

        let insights: Vec<DashboardInsight> = period
            .insights
            .iter()
            .filter(|insight| filter.is_none_or(|f| insight.project_name.as_deref() == Some(f)))
            .cloned()
            .collect();

        let peak_bucket = buckets.iter().map(|b| b.total_tokens).max().unwrap_or(0);
        let chart_max_tokens = if filter.is_some() {
            nice_chart_ceiling(peak_bucket)
        } else {
            period.chart_max_tokens.max(nice_chart_ceiling(peak_bucket))
        };

        DashboardSnapshot {
            period_label: period.period_label.clone(),
            date_range_label: period.date_range_label.clone(),
            filter_label,
            can_step_prev,
            can_step_next,
            work_items_processed,
            work_items_delta_text,
            prs_merged,
            merge_coverage,
            prs_delta_text,
            total_runs,
            succeeded_runs,
            failed_runs,
            total_tokens,
            tokens_delta_text,
            est_cost_cents,
            billed_cost_cents,
            cost_unreported,
            working_time_tenths_hours,
            chart_max_tokens,
            buckets,
            project_tokens,
            providers,
            provider_footnote,
            project_rows: rows,
            highest_token_runs,
            wait_metrics,
            insights,
        }
    }

    fn last_week_primary() -> PeriodData {
        // Matches 01 Dashboard.png exact figures:
        // Total tokens = 18.4M (api-gateway: 11.4M / 62%, marketing-site: 3.6M / 20%, mobile-app: 3.4M / 18%)
        PeriodData {
            offset: 0,
            period_label: "Last week".to_owned(),
            date_range_label: "Mon Nov 9 – Sun Nov 15, 2026".to_owned(),
            work_items_delta_prev: 4,
            prs_delta_prev: 2,
                distinct_merges: None,
            tokens_delta_pct: Some(12),
            billed_cost_cents: 890,
            cost_unreported: false,
            working_time_tenths_hours: 315,
            chart_max_tokens: 5_000_000,
            buckets: vec![
                (
                    "Mon".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_900_000),
                        ("marketing-site".to_owned(), 550_000),
                        ("mobile-app".to_owned(), 400_000),
                    ],
                ),
                (
                    "Tue".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_400_000),
                        ("marketing-site".to_owned(), 650_000),
                        ("mobile-app".to_owned(), 500_000),
                    ],
                ),
                (
                    "Wed".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_100_000),
                        ("marketing-site".to_owned(), 950_000),
                        ("mobile-app".to_owned(), 600_000),
                    ],
                ),
                (
                    "Thu".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_600_000),
                        ("marketing-site".to_owned(), 700_000),
                        ("mobile-app".to_owned(), 1_150_000),
                    ],
                ),
                (
                    "Fri".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_850_000),
                        ("marketing-site".to_owned(), 700_000),
                        ("mobile-app".to_owned(), 700_000),
                    ],
                ),
                (
                    "Sat".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 400_000),
                        ("marketing-site".to_owned(), 50_000),
                        ("mobile-app".to_owned(), 50_000),
                    ],
                ),
                (
                    "Sun".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 150_000),
                        ("marketing-site".to_owned(), 0),
                        ("mobile-app".to_owned(), 0),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 9_100_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 6_800_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 2_500_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 9,
                    prs_merged: 7,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 31,
                    succeeded: 28,
                    failed: 3,
                    est_cost_cents: 3910,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 3,
                    prs_merged: 3,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 12,
                    succeeded: 11,
                    failed: 1,
                    est_cost_cents: 1240,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 2,
                    prs_merged: 1,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 9,
                    succeeded: 7,
                    failed: 2,
                    est_cost_cents: 1170,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![
                HighTokenRun {
                    id: None,
                    rank: 1,
                    title: "Dependency upgrade · run #6".to_owned(),
                    project_name: "mobile-app".to_owned(),
                    subtitle: "Upgrade react-native-reanimated".to_owned(),
                    tokens: 1_380_000,
                    est_cost_cents: 465,
                    cost_is_estimate: false,
                    duration_minutes: 52,
                    outcome_note: "5 loop attempts".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 2,
                    title: "Fix issue · run #36".to_owned(),
                    project_name: "api-gateway".to_owned(),
                    subtitle: "Issue #301 · Header casing".to_owned(),
                    tokens: 1_050_000,
                    est_cost_cents: 340,
                    cost_is_estimate: false,
                    duration_minutes: 41,
                    outcome_note: "Failed after 5 attempts".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 3,
                    title: "Docs refresh · run #10".to_owned(),
                    project_name: "marketing-site".to_owned(),
                    subtitle: "Pricing pages refresh".to_owned(),
                    tokens: 860_000,
                    est_cost_cents: 210,
                    cost_is_estimate: false,
                    duration_minutes: 24,
                    outcome_note: "Read 140 pages for context".to_owned(),
                    is_chat: false,
                },
            ],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 6,
                longest_wait_minutes: 130,
                total_waiting_tenths_hours: 34,
                requests_answered: 38,
                permissions: 21,
                questions: 9,
                reviews: 8,
                timed_out: 3,
                measured_answers: 38, measured_waits: 38 + 3, ..WaitMetrics::default()
            },
            insights: vec![
                DashboardInsight {
                    run_id: None,
                    headline: "Docs refresh failed 2 of its last 3 runs".to_owned(),
                    detail: "Both stopped at the review gate with requested changes.".to_owned(),
                    project_name: Some("marketing-site".to_owned()),
                },
                DashboardInsight {
                    run_id: None,
                    headline: "Dependency upgrade ran out of attempts twice".to_owned(),
                    detail: "Its loop limit is 3; both runs needed 5 or more.".to_owned(),
                    project_name: Some("mobile-app".to_owned()),
                },
                DashboardInsight {
                    run_id: None,
                    headline: "#329 has been queued for 3 days".to_owned(),
                    detail: "api-gateway agent slots were full most of the week. Consider allowing 3 runs at once.".to_owned(),
                    project_name: Some("api-gateway".to_owned()),
                },
            ],
            per_project: None,
        }
    }

    fn week_minus_one() -> PeriodData {
        PeriodData {
            offset: -1,
            period_label: "2 weeks ago".to_owned(),
            date_range_label: "Mon Nov 2 – Sun Nov 8, 2026".to_owned(),
            work_items_delta_prev: 1,
            prs_delta_prev: 1,
            distinct_merges: None,
            tokens_delta_pct: Some(6),
            billed_cost_cents: 740,
            cost_unreported: false,
            working_time_tenths_hours: 274,
            chart_max_tokens: 5_000_000,
            buckets: vec![
                (
                    "Mon".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_650_000),
                        ("marketing-site".to_owned(), 450_000),
                        ("mobile-app".to_owned(), 350_000),
                    ],
                ),
                (
                    "Tue".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_050_000),
                        ("marketing-site".to_owned(), 550_000),
                        ("mobile-app".to_owned(), 450_000),
                    ],
                ),
                (
                    "Wed".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_900_000),
                        ("marketing-site".to_owned(), 700_000),
                        ("mobile-app".to_owned(), 550_000),
                    ],
                ),
                (
                    "Thu".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_200_000),
                        ("marketing-site".to_owned(), 600_000),
                        ("mobile-app".to_owned(), 900_000),
                    ],
                ),
                (
                    "Fri".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_750_000),
                        ("marketing-site".to_owned(), 550_000),
                        ("mobile-app".to_owned(), 600_000),
                    ],
                ),
                (
                    "Sat".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 600_000),
                        ("marketing-site".to_owned(), 150_000),
                        ("mobile-app".to_owned(), 150_000),
                    ],
                ),
                (
                    "Sun".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 250_000),
                        ("marketing-site".to_owned(), 0),
                        ("mobile-app".to_owned(), 0),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 8_200_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 6_100_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 2_100_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 6,
                    prs_merged: 5,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 26,
                    succeeded: 24,
                    failed: 2,
                    est_cost_cents: 3320,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 2,
                    prs_merged: 2,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 10,
                    succeeded: 9,
                    failed: 1,
                    est_cost_cents: 1080,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 2,
                    prs_merged: 2,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 8,
                    succeeded: 7,
                    failed: 1,
                    est_cost_cents: 1090,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![
                HighTokenRun {
                    id: None,
                    rank: 1,
                    title: "Schema migration · run #24".to_owned(),
                    project_name: "api-gateway".to_owned(),
                    subtitle: "Migrate rate-limit buckets to v2".to_owned(),
                    tokens: 1_180_000,
                    est_cost_cents: 385,
                    cost_is_estimate: false,
                    duration_minutes: 46,
                    outcome_note: "Succeeded on 3rd attempt".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 2,
                    title: "Navigation refactor · run #4".to_owned(),
                    project_name: "mobile-app".to_owned(),
                    subtitle: "Typed deep-link routes".to_owned(),
                    tokens: 920_000,
                    est_cost_cents: 295,
                    cost_is_estimate: false,
                    duration_minutes: 38,
                    outcome_note: "Succeeded · 1 review round".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 3,
                    title: "Changelog automation · run #8".to_owned(),
                    project_name: "marketing-site".to_owned(),
                    subtitle: "Weekly release notes pipeline".to_owned(),
                    tokens: 740_000,
                    est_cost_cents: 185,
                    cost_is_estimate: false,
                    duration_minutes: 21,
                    outcome_note: "Succeeded on 1st attempt".to_owned(),
                    is_chat: false,
                },
            ],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 8,
                longest_wait_minutes: 105,
                total_waiting_tenths_hours: 29,
                requests_answered: 31,
                permissions: 17,
                questions: 8,
                reviews: 6,
                timed_out: 2,
                measured_answers: 31,
                measured_waits: 31 + 2,
                ..WaitMetrics::default()
            },
            insights: vec![
                DashboardInsight {
                    run_id: None,
                    headline: "api-gateway test suite slowed by 35%".to_owned(),
                    detail: "Docker fixture startup added ~4 min per run on builder-us-east-01."
                        .to_owned(),
                    project_name: Some("api-gateway".to_owned()),
                },
                DashboardInsight {
                    run_id: None,
                    headline: "mobile-app iOS simulator cache hit 94%".to_owned(),
                    detail: "Saved ~18 min across 8 runs after enabling derived-data caching."
                        .to_owned(),
                    project_name: Some("mobile-app".to_owned()),
                },
            ],
            per_project: None,
        }
    }

    fn week_minus_two() -> PeriodData {
        PeriodData {
            offset: -2,
            period_label: "3 weeks ago".to_owned(),
            date_range_label: "Mon Oct 26 – Sun Nov 1, 2026".to_owned(),
            work_items_delta_prev: -1,
            prs_delta_prev: 0,
            distinct_merges: None,
            tokens_delta_pct: Some(-4),
            billed_cost_cents: 680,
            cost_unreported: false,
            working_time_tenths_hours: 252,
            chart_max_tokens: 5_000_000,
            buckets: vec![
                (
                    "Mon".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_450_000),
                        ("marketing-site".to_owned(), 400_000),
                        ("mobile-app".to_owned(), 350_000),
                    ],
                ),
                (
                    "Tue".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_900_000),
                        ("marketing-site".to_owned(), 500_000),
                        ("mobile-app".to_owned(), 400_000),
                    ],
                ),
                (
                    "Wed".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_800_000),
                        ("marketing-site".to_owned(), 650_000),
                        ("mobile-app".to_owned(), 500_000),
                    ],
                ),
                (
                    "Thu".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_000_000),
                        ("marketing-site".to_owned(), 550_000),
                        ("mobile-app".to_owned(), 750_000),
                    ],
                ),
                (
                    "Fri".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_600_000),
                        ("marketing-site".to_owned(), 500_000),
                        ("mobile-app".to_owned(), 550_000),
                    ],
                ),
                (
                    "Sat".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 450_000),
                        ("marketing-site".to_owned(), 100_000),
                        ("mobile-app".to_owned(), 150_000),
                    ],
                ),
                (
                    "Sun".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 200_000),
                        ("marketing-site".to_owned(), 0),
                        ("mobile-app".to_owned(), 0),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 7_600_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 5_400_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 1_800_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 5,
                    prs_merged: 5,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 22,
                    succeeded: 20,
                    failed: 2,
                    est_cost_cents: 2980,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 2,
                    prs_merged: 2,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 9,
                    succeeded: 8,
                    failed: 1,
                    est_cost_cents: 980,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 2,
                    prs_merged: 1,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 7,
                    succeeded: 6,
                    failed: 1,
                    est_cost_cents: 940,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![HighTokenRun {
                id: None,
                rank: 1,
                title: "OpenTelemetry tracing · run #19".to_owned(),
                project_name: "api-gateway".to_owned(),
                subtitle: "Propagate traceparent across gRPC proxies".to_owned(),
                tokens: 1_040_000,
                est_cost_cents: 325,
                cost_is_estimate: false,
                duration_minutes: 39,
                outcome_note: "Succeeded on 2nd attempt".to_owned(),
                is_chat: false,
            }],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 7,
                longest_wait_minutes: 95,
                total_waiting_tenths_hours: 25,
                requests_answered: 27,
                permissions: 15,
                questions: 7,
                reviews: 5,
                timed_out: 1,
                measured_answers: 27,
                measured_waits: 27 + 1,
                ..WaitMetrics::default()
            },
            insights: vec![DashboardInsight {
                run_id: None,
                headline: "All scheduled maintenance runs passed".to_owned(),
                detail: "Zero retries needed across nightly dependency and lint sweeps.".to_owned(),
                project_name: None,
            }],
            per_project: None,
        }
    }

    fn this_week_in_progress() -> PeriodData {
        PeriodData {
            offset: 1,
            period_label: "This week".to_owned(),
            date_range_label: "Mon Nov 16 – Sun Nov 22, 2026".to_owned(),
            work_items_delta_prev: -5,
            prs_delta_prev: -4,
            distinct_merges: None,
            tokens_delta_pct: Some(-28),
            billed_cost_cents: 590,
            cost_unreported: false,
            working_time_tenths_hours: 218,
            chart_max_tokens: 5_000_000,
            buckets: vec![
                (
                    "Mon".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_050_000),
                        ("marketing-site".to_owned(), 600_000),
                        ("mobile-app".to_owned(), 450_000),
                    ],
                ),
                (
                    "Tue".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 2_250_000),
                        ("marketing-site".to_owned(), 500_000),
                        ("mobile-app".to_owned(), 550_000),
                    ],
                ),
                (
                    "Wed".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_900_000),
                        ("marketing-site".to_owned(), 700_000),
                        ("mobile-app".to_owned(), 650_000),
                    ],
                ),
                (
                    "Thu".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 1_750_000),
                        ("marketing-site".to_owned(), 450_000),
                        ("mobile-app".to_owned(), 550_000),
                    ],
                ),
                (
                    "Fri".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 650_000),
                        ("marketing-site".to_owned(), 150_000),
                        ("mobile-app".to_owned(), 100_000),
                    ],
                ),
                (
                    "Sat".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 0),
                        ("marketing-site".to_owned(), 0),
                        ("mobile-app".to_owned(), 0),
                    ],
                ),
                (
                    "Sun".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 0),
                        ("marketing-site".to_owned(), 0),
                        ("mobile-app".to_owned(), 0),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 6_500_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 5_000_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 1_800_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 6,
                    prs_merged: 4,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 21,
                    succeeded: 19,
                    failed: 2,
                    est_cost_cents: 2740,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 2,
                    prs_merged: 2,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 8,
                    succeeded: 7,
                    failed: 1,
                    est_cost_cents: 840,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 1,
                    prs_merged: 1,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 7,
                    succeeded: 6,
                    failed: 1,
                    est_cost_cents: 890,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![
                HighTokenRun {
                    id: None,
                    rank: 1,
                    title: "Fix issue · run #38".to_owned(),
                    project_name: "api-gateway".to_owned(),
                    subtitle: "Issue #329 · Forwarded header canonicalization".to_owned(),
                    tokens: 940_000,
                    est_cost_cents: 305,
                    cost_is_estimate: false,
                    duration_minutes: 36,
                    outcome_note: "Waiting in Inbox for review".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 2,
                    title: "Dependency upgrade · run #7".to_owned(),
                    project_name: "mobile-app".to_owned(),
                    subtitle: "React Native 0.78 worklet cleanup".to_owned(),
                    tokens: 810_000,
                    est_cost_cents: 260,
                    cost_is_estimate: false,
                    duration_minutes: 29,
                    outcome_note: "Waiting in Inbox for answer".to_owned(),
                    is_chat: false,
                },
            ],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 5,
                longest_wait_minutes: 54,
                total_waiting_tenths_hours: 19,
                requests_answered: 24,
                permissions: 13,
                questions: 6,
                reviews: 5,
                timed_out: 1,
                measured_answers: 24,
                measured_waits: 24 + 1,
                ..WaitMetrics::default()
            },
            insights: vec![DashboardInsight {
                run_id: None,
                headline: "4 requests are waiting in Inbox right now".to_owned(),
                detail: "Answering the two api-gateway items will unblock queued runs.".to_owned(),
                project_name: Some("api-gateway".to_owned()),
            }],
            per_project: None,
        }
    }

    fn month_november() -> PeriodData {
        PeriodData {
            offset: 0,
            period_label: "November 2026".to_owned(),
            date_range_label: "Sun Nov 1 – Mon Nov 30, 2026".to_owned(),
            work_items_delta_prev: 9,
            prs_delta_prev: 7,
            distinct_merges: None,
            tokens_delta_pct: Some(18),
            billed_cost_cents: 2910,
            cost_unreported: false,
            working_time_tenths_hours: 1059,
            chart_max_tokens: 20_000_000,
            buckets: vec![
                (
                    "Wk 1".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 9_400_000),
                        ("marketing-site".to_owned(), 2_700_000),
                        ("mobile-app".to_owned(), 2_700_000),
                    ],
                ),
                (
                    "Wk 2".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 10_400_000),
                        ("marketing-site".to_owned(), 3_000_000),
                        ("mobile-app".to_owned(), 3_000_000),
                    ],
                ),
                (
                    "Wk 3".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 11_400_000),
                        ("marketing-site".to_owned(), 3_600_000),
                        ("mobile-app".to_owned(), 3_400_000),
                    ],
                ),
                (
                    "Wk 4".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 8_600_000),
                        ("marketing-site".to_owned(), 2_400_000),
                        ("mobile-app".to_owned(), 2_300_000),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 31_400_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 23_300_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 8_200_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 26,
                    prs_merged: 21,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 100,
                    succeeded: 91,
                    failed: 9,
                    est_cost_cents: 12950,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 9,
                    prs_merged: 9,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 39,
                    succeeded: 35,
                    failed: 4,
                    est_cost_cents: 4140,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 7,
                    prs_merged: 5,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 31,
                    succeeded: 26,
                    failed: 5,
                    est_cost_cents: 4090,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![
                HighTokenRun {
                    id: None,
                    rank: 1,
                    title: "Dependency upgrade · run #6".to_owned(),
                    project_name: "mobile-app".to_owned(),
                    subtitle: "Upgrade react-native-reanimated".to_owned(),
                    tokens: 1_380_000,
                    est_cost_cents: 465,
                    cost_is_estimate: false,
                    duration_minutes: 52,
                    outcome_note: "5 loop attempts".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 2,
                    title: "Schema migration · run #24".to_owned(),
                    project_name: "api-gateway".to_owned(),
                    subtitle: "Migrate rate-limit buckets to v2".to_owned(),
                    tokens: 1_180_000,
                    est_cost_cents: 385,
                    cost_is_estimate: false,
                    duration_minutes: 46,
                    outcome_note: "Succeeded on 3rd attempt".to_owned(),
                    is_chat: false,
                },
                HighTokenRun {
                    id: None,
                    rank: 3,
                    title: "Fix issue · run #36".to_owned(),
                    project_name: "api-gateway".to_owned(),
                    subtitle: "Issue #301 · Header casing".to_owned(),
                    tokens: 1_050_000,
                    est_cost_cents: 340,
                    cost_is_estimate: false,
                    duration_minutes: 41,
                    outcome_note: "Failed after 5 attempts".to_owned(),
                    is_chat: false,
                },
            ],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 7,
                longest_wait_minutes: 130,
                total_waiting_tenths_hours: 107,
                requests_answered: 120,
                permissions: 66,
                questions: 30,
                reviews: 24,
                timed_out: 7,
                measured_answers: 120,
                measured_waits: 120 + 7,
                ..WaitMetrics::default()
            },
            insights: vec![
                DashboardInsight {
                    run_id: None,
                    headline: "Monthly throughput rose 18% with steady 89% success rate".to_owned(),
                    detail: "152 of 170 runs completed without manual intervention.".to_owned(),
                    project_name: None,
                },
                DashboardInsight {
                    run_id: None,
                    headline: "Dependency upgrade ran out of attempts twice".to_owned(),
                    detail: "Raising the loop limit from 3 to 5 avoids wasted partial runs."
                        .to_owned(),
                    project_name: Some("mobile-app".to_owned()),
                },
                DashboardInsight {
                    run_id: None,
                    headline: "api-gateway slots saturated during Thu–Fri peaks".to_owned(),
                    detail: "Average queue wait reached 4.2 hours during peak PR merges."
                        .to_owned(),
                    project_name: Some("api-gateway".to_owned()),
                },
            ],
            per_project: None,
        }
    }

    fn month_october() -> PeriodData {
        PeriodData {
            offset: -1,
            period_label: "October 2026".to_owned(),
            date_range_label: "Thu Oct 1 – Sat Oct 31, 2026".to_owned(),
            work_items_delta_prev: 5,
            prs_delta_prev: 4,
            distinct_merges: None,
            tokens_delta_pct: Some(9),
            billed_cost_cents: 2420,
            cost_unreported: false,
            working_time_tenths_hours: 894,
            chart_max_tokens: 20_000_000,
            buckets: vec![
                (
                    "Wk 1".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 7_900_000),
                        ("marketing-site".to_owned(), 2_200_000),
                        ("mobile-app".to_owned(), 2_100_000),
                    ],
                ),
                (
                    "Wk 2".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 8_500_000),
                        ("marketing-site".to_owned(), 2_500_000),
                        ("mobile-app".to_owned(), 2_400_000),
                    ],
                ),
                (
                    "Wk 3".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 9_100_000),
                        ("marketing-site".to_owned(), 2_800_000),
                        ("mobile-app".to_owned(), 2_600_000),
                    ],
                ),
                (
                    "Wk 4".to_owned(),
                    vec![
                        ("api-gateway".to_owned(), 8_200_000),
                        ("marketing-site".to_owned(), 2_600_000),
                        ("mobile-app".to_owned(), 2_300_000),
                    ],
                ),
            ],
            providers: vec![
                ProviderUsage {
                    provider_name: "Claude".to_owned(),
                    tokens: 26_800_000,
                },
                ProviderUsage {
                    provider_name: "Codex".to_owned(),
                    tokens: 19_400_000,
                },
                ProviderUsage {
                    provider_name: "Antigravity".to_owned(),
                    tokens: 7_000_000,
                },
            ],
            project_rows: vec![
                ProjectActivityRow {
                    project_name: "api-gateway".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Blue,
                    work_items_processed: 20,
                    prs_merged: 16,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 82,
                    succeeded: 74,
                    failed: 8,
                    est_cost_cents: 10820,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "marketing-site".to_owned(),
                    source: "itsaplan".to_owned(),
                    color: ProjectColor::Orange,
                    work_items_processed: 8,
                    prs_merged: 7,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 34,
                    succeeded: 31,
                    failed: 3,
                    est_cost_cents: 3650,
                    cost_is_estimate: false,
                    chats: 0,
                },
                ProjectActivityRow {
                    project_name: "mobile-app".to_owned(),
                    source: "GitHub".to_owned(),
                    color: ProjectColor::Green,
                    work_items_processed: 5,
                    prs_merged: 5,
                    merge_coverage: MergeCoverage::Recorded,
                    wait_metrics: WaitMetrics::default(),
                    runs: 26,
                    succeeded: 22,
                    failed: 4,
                    est_cost_cents: 3410,
                    cost_is_estimate: false,
                    chats: 0,
                },
            ],
            highest_token_runs: vec![HighTokenRun {
                id: None,
                rank: 1,
                title: "Auth middleware v3 · run #14".to_owned(),
                project_name: "api-gateway".to_owned(),
                subtitle: "Support OAuth 2.1 PKCE token exchange".to_owned(),
                tokens: 1_240_000,
                est_cost_cents: 410,
                cost_is_estimate: false,
                duration_minutes: 49,
                outcome_note: "Succeeded on 2nd attempt".to_owned(),
                is_chat: false,
            }],
            wait_metrics: WaitMetrics {
                median_answer_minutes: 8,
                longest_wait_minutes: 115,
                total_waiting_tenths_hours: 94,
                requests_answered: 102,
                permissions: 57,
                questions: 25,
                reviews: 20,
                timed_out: 5,
                measured_answers: 102,
                measured_waits: 102 + 5,
                ..WaitMetrics::default()
            },
            insights: vec![DashboardInsight {
                run_id: None,
                headline: "Review turnaround improved by 22% over September".to_owned(),
                detail: "Median operator response dropped from 10 min to 8 min.".to_owned(),
                project_name: None,
            }],
            per_project: None,
        }
    }
}

/// How the live Dashboard splits time: into weeks from Monday, a bar a day, or calendar months, a
/// bar for each seven days from the 1st. Periods count back from the one `today` is in.
#[derive(Debug, Clone, Copy)]
struct LiveCalendar {
    granularity: DashboardGranularity,
    today: NaiveDate,
}

impl LiveCalendar {
    /// How many periods before the current one `day` falls (`0` in the current one).
    fn offset_of(self, day: NaiveDate) -> i32 {
        match self.granularity {
            DashboardGranularity::Week => {
                ((week_start(day) - week_start(self.today)).num_days() / 7) as i32
            }
            DashboardGranularity::Month => month_index(day) - month_index(self.today),
        }
    }

    /// Which bar of its period `day` falls in.
    fn bucket_of(self, day: NaiveDate) -> usize {
        match self.granularity {
            DashboardGranularity::Week => day.weekday().num_days_from_monday() as usize,
            DashboardGranularity::Month => (day.day0() / 7) as usize,
        }
    }

    /// The first and last days of the period at `offset`.
    fn days(self, offset: i32) -> (NaiveDate, NaiveDate) {
        match self.granularity {
            DashboardGranularity::Week => {
                let first = week_start(self.today) + TimeDelta::weeks(offset.into());
                (first, first + TimeDelta::days(6))
            }
            DashboardGranularity::Month => {
                let month = month_index(self.today) + offset;
                let first = month_start(month);
                let last = month_start(month + 1).pred_opt().unwrap_or(first);
                (first, last)
            }
        }
    }

    fn bucket_labels(self, offset: i32) -> Vec<String> {
        match self.granularity {
            DashboardGranularity::Week => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                .map(str::to_owned)
                .to_vec(),
            DashboardGranularity::Month => {
                let (_, last) = self.days(offset);
                (1..=last.day().div_ceil(7))
                    .map(|week| format!("Wk {week}"))
                    .collect()
            }
        }
    }

    fn period_label(self, offset: i32) -> String {
        match (self.granularity, offset) {
            (DashboardGranularity::Week, 0) => "This week".to_owned(),
            (DashboardGranularity::Week, -1) => "Last week".to_owned(),
            (DashboardGranularity::Week, _) => format!("{} weeks ago", -offset),
            (DashboardGranularity::Month, _) => self.days(offset).0.format("%B %Y").to_string(),
        }
    }

    /// `Mon Nov 30 – Sun Dec 6, 2026`, with both years when the period spans two.
    fn date_range_label(self, offset: i32) -> String {
        let (first, last) = self.days(offset);
        if first.year() == last.year() {
            format!(
                "{} – {}, {}",
                first.format("%a %b %-d"),
                last.format("%a %b %-d"),
                last.year()
            )
        } else {
            format!(
                "{} – {}",
                first.format("%a %b %-d, %Y"),
                last.format("%a %b %-d, %Y")
            )
        }
    }

    /// Every period from the oldest record through the current one, oldest first.
    fn periods(self, records: &[(NaiveDate, Activity<'_>)]) -> Vec<PeriodData> {
        let oldest = records
            .iter()
            .map(|(day, _)| self.offset_of(*day))
            .min()
            .unwrap_or(0)
            .min(0);
        let mut tallies: Vec<PeriodTally> = (oldest..=0)
            .map(|offset| PeriodTally::new(self.bucket_labels(offset).len()))
            .collect();
        for (day, record) in records {
            let tally = &mut tallies[(self.offset_of(*day) - oldest) as usize];
            match record {
                Activity::Run(run, incomplete) => {
                    tally.add_run(run, self.bucket_of(*day), *incomplete)
                }
                Activity::Deleted(usage) => {
                    tally
                        .projects
                        .entry(usage.project_name.clone())
                        .or_default()
                        .add_usage(UsageAdded {
                            provider: if usage.provider.trim().is_empty() {
                                "Claude"
                            } else {
                                &usage.provider
                            },
                            tokens: usage.tokens,
                            cost_micros: usage.cost_micros,
                            estimated_micros: usage.estimated_micros,
                            cost_is_estimate: usage.cost_is_estimate,
                            cost_unreported: usage.cost_unreported,
                        });
                    tally.add_tokens(self.bucket_of(*day), &usage.project_name, usage.tokens);
                }
                Activity::Chat(turn) => tally.add_chat_turn(turn, self.bucket_of(*day)),
                Activity::Request(name, kind, request, incomplete) => {
                    tally.waits.add(*kind, request, *incomplete);
                    tally
                        .projects
                        .entry((*name).to_owned())
                        .or_default()
                        .waits
                        .add(*kind, request, *incomplete);
                }
                Activity::Merge(projects) => {
                    tally.merges += 1;
                    for name in projects {
                        tally.projects.entry((*name).to_owned()).or_default().merges += 1;
                    }
                }
            }
        }
        let mut previous = PeriodTotals::default();
        tallies
            .into_iter()
            .zip(oldest..=0)
            .map(|(tally, offset)| {
                let (period, totals) = tally.finish(self, offset, &previous);
                previous = totals;
                period
            })
            .collect()
    }
}

/// The Monday of `day`'s week.
fn week_start(day: NaiveDate) -> NaiveDate {
    day - TimeDelta::days(day.weekday().num_days_from_monday().into())
}

/// Months since the start of year 0, so that consecutive months differ by one.
fn month_index(day: NaiveDate) -> i32 {
    day.year() * 12 + day.month0() as i32
}

/// The first day of the month [`month_index`] gives `index`.
fn month_start(index: i32) -> NaiveDate {
    NaiveDate::from_ymd_opt(index.div_euclid(12), index.rem_euclid(12) as u32 + 1, 1)
        .unwrap_or(NaiveDate::MIN)
}

/// `ms` in tenths of an hour, at least one tenth for any time at all.
fn tenths_of_hours(ms: u64) -> u32 {
    if ms == 0 {
        0
    } else {
        ((ms as f64 / 360_000.0).round() as u32).max(1)
    }
}

enum Activity<'a> {
    Run(&'a WorkflowRunSummary, bool),
    Deleted(&'a DeletedRunUsage),
    Chat(&'a ChatUsageRecord),
    Request(&'a str, InboxRequestKind, &'a Request, bool),
    Merge(Vec<&'a str>),
}

/// Durations stay in milliseconds until the median, longest and total are known.
#[derive(Default)]
struct WaitTally {
    metrics: WaitMetrics,
    answers: Vec<u64>,
    longest: u64,
    total: u64,
}

impl WaitTally {
    fn add(&mut self, kind: InboxRequestKind, request: &Request, incomplete: bool) {
        let m = &mut self.metrics;
        // A request may be in a different week or month from its run.
        m.incomplete |= incomplete;
        let Some((resolution, at)) = request.resolution else {
            m.unanswered += 1;
            return;
        };
        match resolution {
            Resolution::Withdrawn => {
                m.unanswered += 1;
                return;
            }
            Resolution::TimedOut => m.timed_out += 1,
            Resolution::Answered => {
                m.requests_answered += 1;
                match kind {
                    InboxRequestKind::Review => m.reviews += 1,
                    InboxRequestKind::Question => m.questions += 1,
                    InboxRequestKind::Permission => m.permissions += 1,
                }
            }
        }
        // A permission and its resolution in one old checkpoint have no
        // independent times. Keep the outcome, omit the unknown duration.
        if at < request.at_ms || (at == request.at_ms && kind == InboxRequestKind::Permission) {
            m.incomplete = true;
            return;
        }
        let ms = (at - request.at_ms) as u64;
        if matches!(resolution, Resolution::Answered) {
            self.answers.push(ms);
        }
        m.measured_waits += 1;
        self.longest = self.longest.max(ms);
        self.total = self.total.saturating_add(ms);
    }

    fn finish(mut self) -> WaitMetrics {
        let minutes = |ms: u64| (ms as f64 / 60_000.0).round() as u32;
        let n = self.answers.len();
        if n > 0 {
            self.answers.sort_unstable();
            self.metrics.median_answer_minutes =
                minutes(self.answers[(n - 1) / 2].midpoint(self.answers[n / 2]));
        }
        self.metrics.measured_answers = n as u32;
        self.metrics.longest_wait_minutes = minutes(self.longest);
        self.metrics.total_waiting_tenths_hours = (self.total as f64 / 360_000.0).round() as u32;
        self.metrics
    }
}

/// One project's share of a live period.
#[derive(Default)]
struct ProjectTally {
    merges: u32,
    waits: WaitTally,
    runs: u32,
    succeeded: u32,
    failed: u32,
    /// Rows group by display name, but work keys are scoped to a project ID.
    processed: BTreeSet<(ProjectId, WorkKey)>,
    chats: u32,
    tokens: u64,
    // Costs add up in millionths of a dollar, as runs and chats keep them, and are rounded to
    // cents only once they're totalled.
    cost_micros: u64,
    /// The part of `cost_micros` that is agents' own figures at list prices: the rest was billed.
    estimated_micros: u64,
    cost_is_estimate: bool,
    /// Some of the runs or chat turns reported no cost for their tokens.
    cost_unreported: bool,
    duration_ms: u64,
    /// Tokens by provider.
    providers: BTreeMap<String, u64>,
}

/// What one run or chat turn used, as the Dashboard adds it up.
struct UsageAdded<'a> {
    provider: &'a str,
    tokens: u64,
    cost_micros: u64,
    estimated_micros: u64,
    cost_is_estimate: bool,
    cost_unreported: bool,
}

impl ProjectTally {
    fn add_usage(&mut self, used: UsageAdded<'_>) {
        let UsageAdded {
            provider,
            tokens,
            cost_micros,
            estimated_micros,
            cost_is_estimate,
            cost_unreported,
        } = used;
        self.tokens = self.tokens.saturating_add(tokens);
        self.cost_micros = self.cost_micros.saturating_add(cost_micros);
        self.estimated_micros = self
            .estimated_micros
            .saturating_add(estimated_micros.min(cost_micros));
        self.cost_is_estimate |= cost_is_estimate;
        self.cost_unreported |= cost_unreported;
        let used = self.providers.entry(provider.to_owned()).or_insert(0);
        *used = used.saturating_add(tokens);
    }
}

/// One chat's turns in a live period.
struct ChatTally {
    title: String,
    project_name: String,
    /// The agent of the chat's latest turn in the period.
    provider: AgentProviderId,
    tokens: u64,
    cost_micros: u64,
    cost_is_estimate: bool,
    turns: u32,
    deleted: bool,
}

/// What a live period's runs and chat turns add up to, before it becomes a [`PeriodData`].
struct PeriodTally {
    merges: u32,
    waits: WaitTally,
    insights: Vec<DashboardInsight>,
    projects: BTreeMap<String, ProjectTally>,
    chats: BTreeMap<String, ChatTally>,
    runs: Vec<HighTokenRun>,
    /// Tokens by project in each of the period's bars.
    buckets: Vec<BTreeMap<String, u64>>,
}

/// What the period after this one measures its changes against.
#[derive(Default)]
struct PeriodTotals {
    merges: u32,
    work_items_processed: u32,
    tokens: u64,
}

impl PeriodTally {
    fn new(buckets: usize) -> Self {
        Self {
            merges: 0,
            waits: WaitTally::default(),
            insights: Vec::new(),
            projects: BTreeMap::new(),
            chats: BTreeMap::new(),
            runs: Vec::new(),
            buckets: vec![BTreeMap::new(); buckets],
        }
    }

    fn add_tokens(&mut self, bucket: usize, project_name: &str, tokens: u64) {
        if let Some(bucket) = self.buckets.get_mut(bucket) {
            let used = bucket.entry(project_name.to_owned()).or_insert(0);
            *used = used.saturating_add(tokens);
        }
    }

    fn add_run(&mut self, run: &WorkflowRunSummary, bucket: usize, incomplete: bool) {
        let provider = if run.provider.trim().is_empty() {
            "Claude"
        } else {
            run.provider.as_str()
        };
        let project = self.projects.entry(run.project_name.clone()).or_default();
        project.runs += 1;
        project.waits.metrics.incomplete |= incomplete;
        self.waits.metrics.incomplete |= incomplete;
        match run.status {
            RunExecutionState::Succeeded => {
                project.succeeded += 1;
                if let Some(key) = &run.work_key
                    && !is_ad_hoc_number(key.number)
                {
                    project.processed.insert((run.project_id, key.clone()));
                }
            }
            RunExecutionState::Failed | RunExecutionState::Stopped => {
                project.failed += 1;
                self.insights.push(DashboardInsight {
                    run_id: Some(run.id.clone()),
                    project_name: Some(run.project_name.clone()),
                    headline: format!(
                        "{} #{} {}",
                        run.workflow_name,
                        run.run_number,
                        run.status.label().to_lowercase()
                    ),
                    detail: format!("{} · Open run", run.project_name),
                });
            }
            _ => {}
        }
        project.add_usage(UsageAdded {
            provider,
            tokens: run.total_tokens,
            cost_micros: run.total_cost_micros,
            estimated_micros: run.estimated_cost_micros,
            cost_is_estimate: run.cost_is_estimate,
            cost_unreported: run.cost_unreported,
        });
        project.duration_ms = project.duration_ms.saturating_add(run.duration_ms);
        self.add_tokens(bucket, &run.project_name, run.total_tokens);
        self.runs.push(HighTokenRun {
            id: Some(run.id.clone()),
            rank: 0,
            title: format!("{} #{}", run.workflow_name, run.run_number),
            project_name: run.project_name.clone(),
            subtitle: run.provider.clone(),
            tokens: run.total_tokens,
            est_cost_cents: micros_to_cents(run.total_cost_micros),
            cost_is_estimate: run.cost_is_estimate,
            duration_minutes: ((run.duration_ms as f64 / 60_000.0).ceil() as u32).max(1),
            outcome_note: run.summary.clone(),
            is_chat: false,
        });
    }

    fn add_chat_turn(&mut self, turn: &ChatUsageRecord, bucket: usize) {
        let estimated_micros = if turn.cost_is_estimate {
            turn.cost_micros
        } else {
            0
        };
        self.projects
            .entry(turn.project_name.clone())
            .or_default()
            .add_usage(UsageAdded {
                provider: &turn.provider.label(),
                tokens: turn.tokens,
                cost_micros: turn.cost_micros,
                estimated_micros,
                cost_is_estimate: turn.cost_is_estimate,
                cost_unreported: turn.cost_unreported,
            });
        self.add_tokens(bucket, &turn.project_name, turn.tokens);
        let chat = self
            .chats
            .entry(turn.chat_id.clone())
            .or_insert_with(|| ChatTally {
                title: turn.title.clone(),
                project_name: turn.project_name.clone(),
                provider: turn.provider.clone(),
                tokens: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                turns: 0,
                deleted: turn.deleted,
            });
        chat.provider.clone_from(&turn.provider);
        chat.tokens = chat.tokens.saturating_add(turn.tokens);
        chat.cost_micros = chat.cost_micros.saturating_add(turn.cost_micros);
        chat.cost_is_estimate |= turn.cost_is_estimate;
        chat.turns += 1;
    }

    fn finish(
        self,
        calendar: LiveCalendar,
        offset: i32,
        previous: &PeriodTotals,
    ) -> (PeriodData, PeriodTotals) {
        let Self {
            mut projects,
            merges,
            waits,
            insights,
            chats,
            runs,
            buckets,
        } = self;
        for chat in chats.values() {
            if let Some(project) = projects.get_mut(&chat.project_name) {
                project.chats += 1;
            }
        }

        let mut heaviest = runs;
        heaviest.extend(chats.into_iter().map(|(id, chat)| {
            let replies = match chat.turns {
                1 => "1 reply".to_owned(),
                n => format!("{n} replies"),
            };
            HighTokenRun {
                id: (!chat.deleted).then_some(id),
                rank: 0,
                title: chat.title,
                project_name: chat.project_name,
                subtitle: format!("Chat · {}", chat.provider.label()),
                tokens: chat.tokens,
                est_cost_cents: micros_to_cents(chat.cost_micros),
                cost_is_estimate: chat.cost_is_estimate,
                duration_minutes: 0,
                outcome_note: if chat.deleted {
                    format!("{replies} · deleted")
                } else {
                    replies
                },
                is_chat: true,
            }
        }));
        heaviest.sort_by_key(|item| std::cmp::Reverse(item.tokens));

        let mut providers: BTreeMap<String, u64> = BTreeMap::new();
        let (mut tokens, mut cost_micros, mut estimated_micros, mut duration_ms) =
            (0u64, 0u64, 0u64, 0u64);
        let cost_unreported = projects.values().any(|project| project.cost_unreported);
        for project in projects.values() {
            for (name, used) in &project.providers {
                let total = providers.entry(name.clone()).or_insert(0);
                *total = total.saturating_add(*used);
            }
            tokens = tokens.saturating_add(project.tokens);
            cost_micros = cost_micros.saturating_add(project.cost_micros);
            estimated_micros = estimated_micros.saturating_add(project.estimated_micros);
            duration_ms = duration_ms.saturating_add(project.duration_ms);
        }
        let work_items_processed: u32 = projects.values().map(|p| p.processed.len() as u32).sum();
        let project_rows = projects
            .iter_mut()
            .map(|(name, tally)| ProjectActivityRow {
                project_name: name.clone(),
                source: "Local runner".to_owned(),
                color: ProjectColor::for_project_name(name),
                work_items_processed: tally.processed.len() as u32,
                prs_merged: tally.merges,
                merge_coverage: MergeCoverage::Recorded,
                wait_metrics: std::mem::take(&mut tally.waits).finish(),
                runs: tally.runs,
                succeeded: tally.succeeded,
                failed: tally.failed,
                est_cost_cents: micros_to_cents(tally.cost_micros),
                cost_is_estimate: tally.cost_is_estimate,
                chats: tally.chats,
            })
            .collect();
        let per_project = projects
            .into_iter()
            .map(|(name, tally)| {
                let usage = ProjectUsage {
                    billed_cost_micros: tally.cost_micros.saturating_sub(tally.estimated_micros),
                    cost_unreported: tally.cost_unreported,
                    duration_ms: tally.duration_ms,
                    providers: tally.providers,
                };
                (name, usage)
            })
            .collect();
        let buckets = calendar
            .bucket_labels(offset)
            .into_iter()
            .zip(buckets)
            .map(|(label, used)| (label, used.into_iter().filter(|(_, t)| *t > 0).collect()))
            .collect();
        let tokens_delta_pct = if previous.tokens == 0 {
            (tokens == 0).then_some(0)
        } else {
            Some(((tokens as f64 / previous.tokens as f64 - 1.0) * 100.0).round() as i32)
        };

        let period = PeriodData {
            offset,
            period_label: calendar.period_label(offset),
            date_range_label: calendar.date_range_label(offset),
            work_items_delta_prev: work_items_processed as i32
                - previous.work_items_processed as i32,
            prs_delta_prev: merges as i32 - previous.merges as i32,
            distinct_merges: Some(merges),
            tokens_delta_pct,
            billed_cost_cents: micros_to_cents(cost_micros.saturating_sub(estimated_micros)),
            cost_unreported,
            working_time_tenths_hours: tenths_of_hours(duration_ms),
            chart_max_tokens: 0,
            buckets,
            providers: providers
                .into_iter()
                .map(|(provider_name, tokens)| ProviderUsage {
                    provider_name,
                    tokens,
                })
                .collect(),
            project_rows,
            highest_token_runs: heaviest,
            wait_metrics: waits.finish(),
            insights,
            per_project: Some(per_project),
        };
        (
            period,
            PeriodTotals {
                merges,
                work_items_processed,
                tokens,
            },
        )
    }
}

/// Formats token counts compactly (e.g. `18.4M`, `1.38M`, `0.86M`, `450K`, `0`).
pub fn format_tokens(tokens: u64) -> String {
    if tokens == 0 {
        return "0".to_owned();
    }
    if tokens >= 10_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1_000_000.0;
        let hundredths = (millions * 100.0).round() as u64 % 10;
        if hundredths == 0 {
            format!("{millions:.1}M")
        } else {
            format!("{millions:.2}M")
        }
    } else if tokens >= 100_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.0}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Formats chart axis tick values cleanly (e.g. `5M`, `2.5M`, `0`).
pub fn format_axis_tokens(tokens: u64) -> String {
    if tokens == 0 {
        return "0".to_owned();
    }
    if tokens >= 1_000_000 {
        let millions = tokens as f64 / 1_000_000.0;
        if (millions - millions.round()).abs() < 0.01 {
            format!("{}M", millions.round() as u64)
        } else {
            format!("{millions:.1}M")
        }
    } else if tokens >= 1_000 {
        format!("{}K", (tokens as f64 / 1_000.0).round() as u64)
    } else {
        tokens.to_string()
    }
}

/// Formats cents as USD currency (e.g. `6320` -> `"$63.20"`).
pub fn format_currency(cents: u64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// Formats tenths of an hour (e.g. `315` -> `"31.5 h"`, `34` -> `"3.4 h"`).
pub fn format_tenths_hours(tenths: u32) -> String {
    format!("{}.{} h", tenths / 10, tenths % 10)
}

/// Formats minutes into human-readable wait durations (e.g. `6` -> `"6 min"`, `130` -> `"2 h 10 m"`).
pub fn format_wait_minutes(minutes: u32) -> String {
    if minutes < 60 {
        format!("{minutes} min")
    } else {
        let hours = minutes / 60;
        let rem = minutes % 60;
        if rem == 0 {
            format!("{hours} h")
        } else {
            format!("{hours} h {rem} m")
        }
    }
}

fn format_count_delta(delta: i32, unit: &str) -> String {
    match delta.cmp(&0) {
        std::cmp::Ordering::Greater => format!("{delta} more than the {unit} before"),
        std::cmp::Ordering::Less => format!("{} fewer than the {unit} before", -delta),
        std::cmp::Ordering::Equal => format!("Same as the {unit} before"),
    }
}

fn format_pct_delta(pct: Option<i32>, unit: &str) -> String {
    let Some(pct) = pct else {
        return format!("Up from none the {unit} before");
    };
    match pct.cmp(&0) {
        std::cmp::Ordering::Greater => format!("Up {pct}% on the {unit} before"),
        std::cmp::Ordering::Less => format!("Down {}% on the {unit} before", -pct),
        std::cmp::Ordering::Equal => format!("Flat on the {unit} before"),
    }
}

fn nice_chart_ceiling(peak: u64) -> u64 {
    if peak == 0 {
        return 1_000_000;
    }
    let candidates = [
        500_000, 1_000_000, 2_000_000, 3_000_000, 4_000_000, 5_000_000, 10_000_000, 15_000_000,
        20_000_000, 25_000_000,
    ];
    for candidate in candidates {
        if peak <= candidate {
            return candidate;
        }
    }
    peak.div_ceil(5_000_000) * 5_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, Utc};
    use factory_github::work_queue::FIRST_AD_HOC_NUMBER;

    /// Wednesday 2 December 2026 at noon, UTC.
    fn now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 2, 12, 0, 0)
            .unwrap()
    }

    /// Noon UTC on `day` of `month`, 2026.
    fn noon(month: u32, day: u32) -> i64 {
        Utc.with_ymd_and_hms(2026, month, day, 12, 0, 0)
            .unwrap()
            .timestamp()
    }

    /// A succeeded two-minute Claude run of `project`, started at `started_at`, whose cost was
    /// all billed.
    fn run(project: &str, started_at: i64, tokens: u64, cost_micros: u64) -> WorkflowRunSummary {
        WorkflowRunSummary {
            account_summary: None,
            id: format!("run-{project}-{started_at}"),
            project_id: 1,
            project_name: project.to_owned(),
            workflow_id: "fix".to_owned(),
            workflow_name: "Fix issue".to_owned(),
            run_number: 1,
            status: RunExecutionState::Succeeded,
            provider: "Claude".to_owned(),
            work_key: None,
            branch_name: String::new(),
            total_tokens: tokens,
            total_cost_micros: cost_micros,
            estimated_cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
            duration_ms: 120_000,
            summary: "Done".to_owned(),
            started_at,
            finished_at: Some(started_at + 120),
        }
    }

    /// One turn of chat `id` in `project`, recorded at `recorded_at`, whose cost was billed.
    fn turn(
        id: &str,
        project: &str,
        provider: AgentProviderId,
        tokens: u64,
        cost_micros: u64,
        recorded_at: i64,
    ) -> ChatUsageRecord {
        ChatUsageRecord {
            chat_id: id.to_owned(),
            project_name: project.to_owned(),
            title: format!("Chat {id}"),
            provider,
            tokens,
            cost_micros,
            cost_is_estimate: false,
            recorded_at,
            deleted: false,
            cost_unreported: false,
        }
    }

    fn period(
        dataset: &DashboardDataset,
        granularity: DashboardGranularity,
        period_offset: i32,
    ) -> DashboardSnapshot {
        dataset.snapshot(
            &DashboardQuery {
                granularity,
                period_offset,
                project_filter: None,
            },
            &[],
        )
    }

    fn filtered(dataset: &DashboardDataset, project: &str) -> DashboardSnapshot {
        dataset.snapshot(
            &DashboardQuery {
                project_filter: Some(project.to_owned()),
                ..DashboardQuery::default()
            },
            &[],
        )
    }

    fn recorded_requests(events: &[(i64, &str)]) -> WaitMetrics {
        let db = crate::ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let mut run = run("api", noon(12, 1) + events[0].0 * 60, 0, 0);
        run.project_id = project.id;
        run.finished_at = Some(noon(12, 1) + events.last().unwrap().0 * 60);
        for &(minute, event) in events {
            db.append_run_events(
                &run.id,
                project.id,
                noon(12, 1) * 1000 + minute * 60_000,
                &[event.to_owned()],
            )
            .unwrap();
        }
        let history = db.dashboard_requests().unwrap();
        let dataset =
            DashboardDataset::from_records_at(&[run], &[], &history, &BTreeMap::new(), &now());
        let week = period(&dataset, DashboardGranularity::Week, 0);
        assert_eq!(week.wait_metrics, week.project_rows[0].wait_metrics);
        assert_eq!(week.wait_metrics, filtered(&dataset, "api").wait_metrics);
        assert_eq!(
            week.wait_metrics,
            period(&dataset, DashboardGranularity::Month, 0).wait_metrics
        );
        week.wait_metrics
    }

    #[test]
    fn request_ids_survive_reannouncements_but_are_scoped_to_the_kind() {
        let metrics = recorded_requests(&[
            (0, r#"{"kind":"run_started"}"#),
            (
                0,
                r#"{"kind":"permission_requested","prompt":{"id":"same"}}"#,
            ),
            (0, r#"{"kind":"questions_requested","id":"same"}"#),
            (
                0,
                r#"{"kind":"permission_requested","prompt":{"id":"later"}}"#,
            ),
            (
                0,
                r#"{"kind":"permission_requested","prompt":{"id":"stopped"}}"#,
            ),
            (
                1,
                r#"{"kind":"permission_requested","prompt":{"id":"same"}}"#,
            ),
            (
                2,
                r#"{"kind":"permission_settled","prompt_id":"same","how":"denied"}"#,
            ),
            (
                3,
                r#"{"kind":"permission_settled","prompt_id":"same","how":"denied"}"#,
            ),
            (4, r#"{"kind":"answers_saved","id":"same"}"#),
            (
                5,
                r#"{"kind":"permission_settled","prompt_id":"stopped","how":"withdrawn"}"#,
            ),
            (
                6,
                r#"{"kind":"approval_requested","gate_id":"open","step_index":3}"#,
            ),
            (
                7,
                r#"{"kind":"step_finished","step_index":4,"status":"timed_out"}"#,
            ),
            (
                12,
                r#"{"kind":"permission_settled","prompt_id":"later","how":"timed_out"}"#,
            ),
            (13, r#"{"kind":"run_finished"}"#),
        ]);
        assert_eq!(
            metrics.summary_sentence(),
            "2 requests answered · 1 permission · 1 question · 2 unanswered · 1 timed out"
        );
        assert_eq!(metrics.median_answer_minutes, 3);
        assert_eq!(metrics.longest_wait_minutes, 12);
        assert_eq!(metrics.total_waiting_tenths_hours, 3);
    }

    #[test]
    fn damaged_history_preserves_known_answers_but_never_invents_waits() {
        let metrics = recorded_requests(&[
            (0, r#"{"kind":"run_started"}"#),
            (0, "invalid"),
            (1, r#"{"kind":"answers_saved","id":"missing"}"#),
            (2, r#"{"kind":"questions_requested","id":"q"}"#),
            (1, r#"{"kind":"answers_saved","id":"q"}"#),
            (3, r#"{"kind":"permission_requested","prompt":{"id":"p"}}"#),
            (
                3,
                r#"{"kind":"permission_settled","prompt_id":"p","how":"allowed"}"#,
            ),
            (4, r#"{"kind":"run_finished"}"#),
        ]);
        assert!(metrics.incomplete);
        assert_eq!(metrics.requests_answered, 2);
        assert_eq!(metrics.measured_waits, 0);
        assert_eq!(metrics.measured_answers, 0);
    }

    #[test]
    fn requests_in_a_later_period_keep_their_history_warning() {
        // The run started on the preceding Sunday and lost its final events.
        let metrics = recorded_requests(&[
            (-2 * 24 * 60, r#"{"kind":"run_started"}"#),
            (0, r#"{"kind":"questions_requested","id":"q"}"#),
        ]);
        assert_eq!(metrics.unanswered, 1);
        assert!(metrics.incomplete);
    }

    #[test]
    fn a_gate_saved_with_its_answer_can_recover_its_own_duration() {
        let metrics = recorded_requests(&[
            (0, r#"{"kind":"run_started"}"#),
            (
                7,
                r#"{"kind":"approval_requested","gate_id":"review","step_index":2}"#,
            ),
            (
                7,
                r#"{"kind":"step_finished","step_index":2,"status":"done","duration_ms":300000}"#,
            ),
            (7, r#"{"kind":"run_finished"}"#),
        ]);
        assert_eq!(metrics.reviews, 1);
        assert_eq!(metrics.median_answer_minutes, 5);
        assert!(!metrics.incomplete);
    }

    fn bucket_totals(snap: &DashboardSnapshot) -> Vec<(&str, u64)> {
        snap.buckets
            .iter()
            .map(|b| (b.label.as_str(), b.total_tokens))
            .collect()
    }

    #[test]
    fn estimated_costs_are_marked_and_left_out_of_what_was_billed() {
        // A run with a billed Claude step (10 cents) and a step of Claude on a subscription, whose
        // cost is Claude's own figure at API rates (30 cents).
        let estimated = WorkflowRunSummary {
            cost_is_estimate: true,
            estimated_cost_micros: 300_000,
            ..run("api", noon(12, 1), 10_000, 400_000)
        };
        let billed = run("api", noon(12, 1), 10_000, 400_000);
        // A chat on a Claude subscription: all of it at list prices.
        let chat_turn = || ChatUsageRecord {
            cost_is_estimate: true,
            ..turn(
                "a",
                "web",
                AgentProviderId::from_static("claude"),
                12_500,
                60_000,
                noon(12, 2),
            )
        };
        let dataset = DashboardDataset::from_usage_at(
            &[estimated, billed],
            &[chat_turn(), chat_turn()],
            &now(),
        );
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);

        assert_eq!(snap.est_cost_cents, 92);
        assert_eq!(snap.billed_cost_cents, 92 - 30 - 12);
        assert_eq!(snap.provider_footnote, BILLED_NOTE);
        assert!(!snap.cost_unreported);
        let rows: Vec<(&str, u64, bool)> = snap
            .project_rows
            .iter()
            .map(|r| {
                (
                    r.project_name.as_str(),
                    r.est_cost_cents,
                    r.cost_is_estimate,
                )
            })
            .collect();
        assert_eq!(rows, vec![("api", 80, true), ("web", 12, true)]);
        let heaviest: Vec<(&str, bool)> = snap
            .highest_token_runs
            .iter()
            .map(|r| (r.title.as_str(), r.cost_is_estimate))
            .collect();
        assert_eq!(
            heaviest,
            vec![
                ("Chat a", true),
                ("Fix issue #1", true),
                ("Fix issue #1", false)
            ]
        );
    }

    /// Bruk keeps no price list: a run or chat whose agent reported only tokens adds them and no
    /// cost, and the Dashboard says its costs cover only the runs and chats that reported one.
    #[test]
    fn costs_that_cover_only_what_reported_one_say_so() {
        // A Claude run that reported its cost, and a Codex chat that reported only its tokens.
        let claude = run("api", noon(12, 1), 10_000, 400_000);
        let codex = ChatUsageRecord {
            cost_unreported: true,
            ..turn(
                "a",
                "web",
                AgentProviderId::from_static("codex"),
                20_000,
                0,
                noon(12, 2),
            )
        };
        let dataset =
            DashboardDataset::from_usage_at(std::slice::from_ref(&claude), &[codex], &now());
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);
        assert_eq!(snap.total_tokens, 30_000);
        assert_eq!((snap.est_cost_cents, snap.billed_cost_cents), (40, 40));
        assert!(snap.cost_unreported);
        assert_eq!(
            snap.provider_footnote,
            format!("{BILLED_NOTE} {COVERAGE_NOTE}")
        );
        // Filtered to the project whose run reported its cost, the note isn't needed.
        assert!(!filtered(&dataset, "api").cost_unreported);
        assert!(filtered(&dataset, "web").cost_unreported);

        // A Codex run, the same.
        let codex_run = WorkflowRunSummary {
            provider: "Codex".to_owned(),
            total_cost_micros: 0,
            cost_unreported: true,
            ..run("api", noon(12, 1), 20_000, 0)
        };
        let dataset = DashboardDataset::from_usage_at(&[claude, codex_run], &[], &now());
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);
        assert_eq!((snap.total_tokens, snap.est_cost_cents), (30_000, 40));
        assert!(snap.cost_unreported);
    }

    #[test]
    fn runs_costing_fractions_of_a_cent_add_up_before_they_are_rounded() {
        // Three runs of four tenths of a cent each: none comes to a whole cent on its own.
        let runs = [noon(11, 30), noon(12, 1), noon(12, 2)].map(|at| run("api", at, 1_000, 4_000));
        let dataset = DashboardDataset::from_usage_at(&runs, &[], &now());
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);

        assert_eq!(snap.est_cost_cents, 1);
        assert_eq!(snap.billed_cost_cents, 1);
        assert_eq!(snap.project_rows[0].est_cost_cents, 1);
    }

    #[test]
    fn chat_usage_counts_toward_every_dashboard_total() {
        let fix = run("api", noon(12, 1), 10_000, 400_000);
        let deleted = |tokens| ChatUsageRecord {
            deleted: true,
            ..turn(
                "b",
                "web",
                AgentProviderId::from_static("codex"),
                tokens,
                0,
                noon(12, 2),
            )
        };
        let turns = vec![
            turn(
                "a",
                "api",
                AgentProviderId::from_static("claude"),
                12_500,
                60_000,
                noon(11, 30),
            ),
            turn(
                "a",
                "api",
                AgentProviderId::from_static("claude"),
                12_500,
                60_000,
                noon(12, 1),
            ),
            deleted(1_500),
            deleted(2_500),
        ];
        let dataset = DashboardDataset::from_usage_at(&[fix], &turns, &now());
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);

        assert_eq!(snap.total_tokens, 39_000);
        assert_eq!(snap.billed_cost_cents, 52);
        assert_eq!(snap.date_range_label, "Mon Nov 30 – Sun Dec 6, 2026");
        let providers: Vec<(&str, u64)> = snap
            .providers
            .iter()
            .map(|p| (p.provider_name.as_str(), p.tokens))
            .collect();
        assert_eq!(providers, vec![("Claude", 35_000), ("Codex", 4_000)]);
        let rows: Vec<(&str, u32, u32, u64)> = snap
            .project_rows
            .iter()
            .map(|r| (r.project_name.as_str(), r.runs, r.chats, r.est_cost_cents))
            .collect();
        assert_eq!(rows, vec![("api", 1, 1, 52), ("web", 0, 1, 0)]);
        let heaviest: Vec<(u8, &str, bool, &str, &str)> = snap
            .highest_token_runs
            .iter()
            .map(|r| {
                (
                    r.rank,
                    r.title.as_str(),
                    r.is_chat,
                    r.subtitle.as_str(),
                    r.outcome_note.as_str(),
                )
            })
            .collect();
        assert_eq!(
            heaviest,
            vec![
                (1, "Chat a", true, "Chat · Claude", "2 replies"),
                (2, "Fix issue #1", false, "Claude", "Done"),
                (3, "Chat b", true, "Chat · Codex", "2 replies · deleted"),
            ]
        );

        // Filtering to a project keeps only its share.
        assert_eq!(filtered(&dataset, "web").total_tokens, 4_000);
        assert!(
            DashboardDataset::from_usage_at(&[], &[], &now())
                .snapshot(&DashboardQuery::default(), &[])
                .is_empty()
        );
    }

    #[test]
    fn runs_and_chat_turns_count_in_the_week_and_month_they_happened() {
        let runs = [
            run("api", noon(11, 30), 1_000, 0),
            run("api", noon(11, 24), 2_000, 0),
            run("web", noon(10, 31), 4_000, 0),
        ];
        let turns = [
            turn(
                "a",
                "web",
                AgentProviderId::from_static("claude"),
                500,
                0,
                noon(11, 26),
            ),
            turn(
                "b",
                "api",
                AgentProviderId::from_static("claude"),
                300,
                0,
                noon(12, 1),
            ),
        ];
        let dataset = DashboardDataset::from_usage_at(&runs, &turns, &now());
        let week = |offset| period(&dataset, DashboardGranularity::Week, offset);
        let month = |offset| period(&dataset, DashboardGranularity::Month, offset);

        // Weeks run Monday to Sunday, back to the oldest record's.
        assert_eq!(dataset.period_offsets(DashboardGranularity::Week), (-5, 0));
        let this_week = week(0);
        assert_eq!(this_week.period_label, "This week");
        assert_eq!(this_week.date_range_label, "Mon Nov 30 – Sun Dec 6, 2026");
        assert_eq!((this_week.total_runs, this_week.total_tokens), (1, 1_300));
        assert_eq!(
            bucket_totals(&this_week),
            vec![
                ("Mon", 1_000),
                ("Tue", 300),
                ("Wed", 0),
                ("Thu", 0),
                ("Fri", 0),
                ("Sat", 0),
                ("Sun", 0)
            ]
        );
        assert_eq!(this_week.tokens_delta_text, "Down 48% on the week before");
        assert!(this_week.can_step_prev && !this_week.can_step_next);

        let last_week = week(-1);
        assert_eq!(last_week.period_label, "Last week");
        assert_eq!(last_week.date_range_label, "Mon Nov 23 – Sun Nov 29, 2026");
        let rows: Vec<(&str, u32, u32)> = last_week
            .project_rows
            .iter()
            .map(|r| (r.project_name.as_str(), r.runs, r.chats))
            .collect();
        assert_eq!(rows, vec![("api", 1, 0), ("web", 0, 1)]);
        assert_eq!(last_week.total_tokens, 2_500);
        assert_eq!(last_week.tokens_delta_text, "Up from none the week before");

        let quiet_week = week(-3);
        assert_eq!(quiet_week.period_label, "3 weeks ago");
        assert_eq!(quiet_week.date_range_label, "Mon Nov 9 – Sun Nov 15, 2026");
        assert_eq!(quiet_week.total_tokens, 0);
        assert_eq!(quiet_week.buckets.len(), 7);
        assert_eq!(quiet_week.tokens_delta_text, "Flat on the week before");

        let oldest = week(-5);
        assert_eq!(oldest.date_range_label, "Mon Oct 26 – Sun Nov 1, 2026");
        assert_eq!(oldest.total_tokens, 4_000);
        assert_eq!(oldest.buckets[5].total_tokens, 4_000);
        assert!(!oldest.can_step_prev);

        // Months are the calendar's, a bar for each seven days from the 1st.
        assert_eq!(dataset.period_offsets(DashboardGranularity::Month), (-2, 0));
        let december = month(0);
        assert_eq!(december.period_label, "December 2026");
        assert_eq!(december.date_range_label, "Tue Dec 1 – Thu Dec 31, 2026");
        assert_eq!(
            bucket_totals(&december),
            vec![
                ("Wk 1", 300),
                ("Wk 2", 0),
                ("Wk 3", 0),
                ("Wk 4", 0),
                ("Wk 5", 0)
            ]
        );
        assert_eq!(december.tokens_delta_text, "Down 91% on the month before");
        let november = month(-1);
        assert_eq!(november.period_label, "November 2026");
        assert_eq!(november.total_runs, 2);
        assert_eq!(
            bucket_totals(&november),
            vec![
                ("Wk 1", 0),
                ("Wk 2", 0),
                ("Wk 3", 0),
                ("Wk 4", 2_500),
                ("Wk 5", 1_000)
            ]
        );
        let october = month(-2);
        assert_eq!(october.date_range_label, "Thu Oct 1 – Sat Oct 31, 2026");
        assert_eq!(october.total_tokens, 4_000);

        // A registered project with nothing recorded is listed in the current period only.
        let docs = Project {
            id: 9,
            name: "docs".to_owned(),
            root_path: "/src/docs".into(),
            default_branch: "main".to_owned(),
            description: String::new(),
        };
        let listed = |offset| {
            dataset
                .snapshot(
                    &DashboardQuery {
                        period_offset: offset,
                        ..DashboardQuery::default()
                    },
                    std::slice::from_ref(&docs),
                )
                .project_rows
                .iter()
                .any(|r| r.project_name == "docs")
        };
        assert!(listed(0));
        assert!(!listed(-1));
    }

    #[test]
    fn days_follow_the_local_time_zone() {
        // Sunday 29 November at 10 pm in New York is already Monday in UTC.
        let late_sunday = Utc
            .with_ymd_and_hms(2026, 11, 30, 3, 0, 0)
            .unwrap()
            .timestamp();
        let runs = [run("api", late_sunday, 1_000, 0)];
        let new_york = now().with_timezone(&FixedOffset::west_opt(5 * 3_600).unwrap());

        let local = DashboardDataset::from_usage_at(&runs, &[], &new_york);
        assert_eq!(period(&local, DashboardGranularity::Week, 0).total_runs, 0);
        assert_eq!(period(&local, DashboardGranularity::Week, -1).total_runs, 1);
        assert_eq!(
            period(&local, DashboardGranularity::Month, -1).total_runs,
            1
        );

        let utc = DashboardDataset::from_usage_at(&runs, &[], &now());
        assert_eq!(period(&utc, DashboardGranularity::Week, 0).total_runs, 1);
    }

    #[test]
    fn periods_spanning_two_years_and_short_months_are_labelled_by_their_days() {
        let new_year = LiveCalendar {
            granularity: DashboardGranularity::Week,
            today: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
        };
        assert_eq!(
            new_year.date_range_label(0),
            "Mon Dec 28, 2026 – Sun Jan 3, 2027"
        );
        assert_eq!(new_year.period_label(-2), "2 weeks ago");
        let february = LiveCalendar {
            granularity: DashboardGranularity::Month,
            today: NaiveDate::from_ymd_opt(2027, 3, 15).unwrap(),
        };
        assert_eq!(february.period_label(-1), "February 2027");
        assert_eq!(
            february.date_range_label(-1),
            "Mon Feb 1 – Sun Feb 28, 2027"
        );
        assert_eq!(february.bucket_labels(-1), ["Wk 1", "Wk 2", "Wk 3", "Wk 4"]);
        assert_eq!(february.period_label(-3), "December 2026");
    }

    #[test]
    fn future_records_count_in_the_current_period() {
        // A clock set wrong once stamps a run next year.
        let runs = [run("api", noon(12, 1) + 365 * 86_400, 1_000, 0)];
        let dataset = DashboardDataset::from_usage_at(&runs, &[], &now());
        assert_eq!(dataset.period_offsets(DashboardGranularity::Week), (0, 0));
        assert_eq!(
            period(&dataset, DashboardGranularity::Week, 0).total_runs,
            1
        );
    }

    #[test]
    fn work_items_processed_counts_distinct_successes_in_each_period() {
        use factory_types::{ProjectSourceId, WorkKind};

        let item =
            |source: &str, kind, number| WorkKey::new(ProjectSourceId::new(source), kind, number);
        let issue = item("github", WorkKind::Issue, 7);
        let success = |key: &WorkKey, at| WorkflowRunSummary {
            work_key: Some(key.clone()),
            ..run("api", at, 100, 0)
        };
        let at = noon(12, 1);
        let earlier = item("github", WorkKind::Issue, 9);
        let runs = [
            success(&earlier, noon(11, 25)),
            success(&issue, at),
            success(&issue, at + 300),
            WorkflowRunSummary {
                status: RunExecutionState::Failed,
                ..success(&issue, at + 600)
            },
            WorkflowRunSummary {
                status: RunExecutionState::Failed,
                ..success(&earlier, at + 900)
            },
            success(&item("second", WorkKind::Issue, 7), at + 1200),
            success(&item("github", WorkKind::PullRequest, 7), at + 1500),
            success(
                &item("github", WorkKind::Issue, FIRST_AD_HOC_NUMBER),
                at + 1800,
            ),
            run("api", at + 2100, 100, 0),
            WorkflowRunSummary {
                project_id: 2,
                work_key: Some(issue),
                ..run("web", at, 100, 0)
            },
        ];
        let dataset = DashboardDataset::from_usage_at(&runs, &[], &now());
        assert_eq!(filtered(&dataset, "api").work_items_processed, 3);
        for (granularity, comparison) in [
            (DashboardGranularity::Week, "3 more than the week before"),
            (DashboardGranularity::Month, "3 more than the month before"),
        ] {
            let snap = period(&dataset, granularity, 0);
            assert_eq!(snap.work_items_processed, 4);
            assert_eq!(snap.work_items_delta_text, comparison);
            assert_eq!(
                (snap.total_runs, snap.succeeded_runs, snap.failed_runs),
                (9, 7, 2)
            );
            let rows: Vec<_> = snap
                .project_rows
                .iter()
                .map(|r| (r.project_name.as_str(), r.work_items_processed, r.succeeded))
                .collect();
            assert_eq!(rows, [("api", 3, 6), ("web", 1, 1)]);
            assert_eq!(period(&dataset, granularity, -1).work_items_processed, 1);
        }
    }

    #[test]
    fn highest_token_runs_are_the_top_five_of_the_filtered_project() {
        let mut runs: Vec<WorkflowRunSummary> = (1..=6)
            .map(|n| run("big", noon(12, 1), 10_000 * n, 0))
            .collect();
        runs.push(run("small", noon(12, 1), 100, 0));
        runs.push(run("small", noon(12, 2), 200, 0));
        let dataset = DashboardDataset::from_usage_at(&runs, &[], &now());

        let everything = dataset.snapshot(&DashboardQuery::default(), &[]);
        let top: Vec<(u8, &str, u64)> = everything
            .highest_token_runs
            .iter()
            .map(|r| (r.rank, r.project_name.as_str(), r.tokens))
            .collect();
        assert_eq!(
            top,
            vec![
                (1, "big", 60_000),
                (2, "big", 50_000),
                (3, "big", 40_000),
                (4, "big", 30_000),
                (5, "big", 20_000)
            ]
        );

        let small = filtered(&dataset, "small");
        let top: Vec<(u8, u64)> = small
            .highest_token_runs
            .iter()
            .map(|r| (r.rank, r.tokens))
            .collect();
        assert_eq!(top, vec![(1, 200), (2, 100)]);
    }

    #[test]
    fn a_filtered_view_counts_the_projects_own_cost_time_and_providers() {
        // api's Claude run was billed; web's chat is Claude on a subscription, whose cost is
        // Claude's own figure at API rates.
        let runs = [run("api", noon(12, 1), 10_000, 400_000)];
        let turns = [ChatUsageRecord {
            cost_is_estimate: true,
            ..turn(
                "a",
                "web",
                AgentProviderId::from_static("claude"),
                30_000,
                900_000,
                noon(12, 2),
            )
        }];
        let dataset = DashboardDataset::from_usage_at(&runs, &turns, &now());
        let providers = |snap: &DashboardSnapshot| -> Vec<(String, u64)> {
            snap.providers
                .iter()
                .map(|p| (p.provider_name.clone(), p.tokens))
                .collect()
        };

        let everything = dataset.snapshot(&DashboardQuery::default(), &[]);
        assert_eq!(everything.billed_cost_cents, 40);
        assert_eq!(everything.working_time_tenths_hours, 1);

        let web = filtered(&dataset, "web");
        assert_eq!(web.billed_cost_cents, 0);
        assert_eq!(web.working_time_tenths_hours, 0);
        assert_eq!(providers(&web), vec![("Claude".to_owned(), 30_000)]);

        let api = filtered(&dataset, "api");
        assert_eq!(api.billed_cost_cents, 40);
        assert_eq!(api.working_time_tenths_hours, 1);
        assert_eq!(providers(&api), vec![("Claude".to_owned(), 10_000)]);

        let unknown = filtered(&dataset, "docs");
        assert_eq!((unknown.billed_cost_cents, unknown.total_tokens), (0, 0));
        assert!(unknown.providers.is_empty());
    }

    #[test]
    fn a_dataset_built_on_an_earlier_day_is_out_of_date() {
        let long_ago = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2020, 1, 1, 12, 0, 0)
            .unwrap();
        let runs = [run("api", long_ago.timestamp(), 1_000, 0)];
        assert!(DashboardDataset::from_usage_at(&runs, &[], &long_ago).is_out_of_date());
        assert!(!DashboardDataset::empty().is_out_of_date());
    }

    /// A live dataset is out of date once the calendar of the zone it was built in moves on to
    /// another day, and not before.
    #[test]
    fn a_dataset_is_out_of_date_once_its_day_is_over() {
        let december = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        let runs = [run("api", noon(12, 1), 1_000, 0)];

        let built_at_noon = DashboardDataset::from_usage_at(&runs, &[], &now());
        assert!(!built_at_noon.is_out_of_date_on(december(2)));
        assert!(built_at_noon.is_out_of_date_on(december(3)));
        // A clock set back to an earlier day still builds it again.
        assert!(built_at_noon.is_out_of_date_on(december(1)));

        // The last second of 2 December in New York, already the 3rd in UTC.
        let new_york = FixedOffset::west_opt(5 * 60 * 60).unwrap();
        let last_second = new_york.with_ymd_and_hms(2026, 12, 2, 23, 59, 59).unwrap();
        let built_at_midnight = DashboardDataset::from_usage_at(&runs, &[], &last_second);
        assert!(!built_at_midnight.is_out_of_date_on(last_second.date_naive()));
        let next_second = last_second + TimeDelta::seconds(1);
        assert_eq!(next_second.date_naive(), december(3));
        assert!(built_at_midnight.is_out_of_date_on(next_second.date_naive()));

        // The sample and empty datasets weren't built on a day, and never are.
        assert!(!DashboardDataset::sample().is_out_of_date_on(december(3)));
        assert!(!DashboardDataset::empty().is_out_of_date_on(december(3)));
    }

    #[test]
    fn default_last_week_snapshot_matches_reference_metrics() {
        let dataset = DashboardDataset::sample();
        let snap = dataset.snapshot(&DashboardQuery::default(), &[]);

        assert_eq!(snap.period_label, "Last week");
        assert_eq!(snap.date_range_label, "Mon Nov 9 – Sun Nov 15, 2026");
        assert_eq!(snap.work_items_processed, 14);
        assert_eq!(snap.work_items_delta_text, "4 more than the week before");
        assert_eq!(snap.prs_merged, 11);
        assert_eq!(snap.prs_delta_text, "2 more than the week before");
        assert_eq!(snap.total_runs, 52);
        assert_eq!(snap.succeeded_runs, 46);
        assert_eq!(snap.failed_runs, 6);
        assert_eq!(format_tokens(snap.total_tokens), "18.4M");
        assert_eq!(snap.tokens_delta_text, "Up 12% on the week before");
        assert_eq!(format_currency(snap.est_cost_cents), "$63.20");
        assert_eq!(format_currency(snap.billed_cost_cents), "$8.90");
        assert_eq!(
            format_tenths_hours(snap.working_time_tenths_hours),
            "31.5 h"
        );

        assert_eq!(snap.project_tokens.len(), 3);
        assert_eq!(snap.project_tokens[0].project_name, "api-gateway");
        assert_eq!(format_tokens(snap.project_tokens[0].tokens), "11.4M");
        assert_eq!(snap.project_tokens[0].share_pct, 62);
        assert_eq!(snap.project_tokens[1].project_name, "marketing-site");
        assert_eq!(format_tokens(snap.project_tokens[1].tokens), "3.6M");
        assert_eq!(snap.project_tokens[1].share_pct, 20);
        assert_eq!(snap.project_tokens[2].project_name, "mobile-app");
        assert_eq!(format_tokens(snap.project_tokens[2].tokens), "3.4M");
        assert_eq!(snap.project_tokens[2].share_pct, 18);

        assert_eq!(
            format_wait_minutes(snap.wait_metrics.median_answer_minutes),
            "6 min"
        );
        assert_eq!(
            format_wait_minutes(snap.wait_metrics.longest_wait_minutes),
            "2 h 10 m"
        );
        assert_eq!(
            format_tenths_hours(snap.wait_metrics.total_waiting_tenths_hours),
            "3.4 h"
        );
        assert_eq!(
            snap.wait_metrics.summary_sentence(),
            "38 requests answered · 21 permissions · 9 questions · 8 reviews · 3 timed out"
        );
    }

    #[test]
    fn filters_snapshot_to_single_project() {
        let dataset = DashboardDataset::sample();
        let query = DashboardQuery {
            granularity: DashboardGranularity::Week,
            period_offset: 0,
            project_filter: Some("api-gateway".to_owned()),
        };
        let snap = dataset.snapshot(&query, &[]);

        assert_eq!(snap.filter_label, "api-gateway");
        assert_eq!(snap.work_items_processed, 9);
        assert_eq!(snap.prs_merged, 7);
        assert_eq!(snap.total_runs, 31);
        assert_eq!(format_tokens(snap.total_tokens), "11.4M");
        assert_eq!(snap.project_rows.len(), 1);
        assert_eq!(snap.highest_token_runs.len(), 1);
        assert_eq!(snap.highest_token_runs[0].project_name, "api-gateway");
        assert_eq!(snap.insights.len(), 1);
    }

    #[test]
    fn switches_to_month_granularity_and_previous_periods() {
        let dataset = DashboardDataset::sample();
        let month_snap = dataset.snapshot(
            &DashboardQuery {
                granularity: DashboardGranularity::Month,
                period_offset: 0,
                project_filter: None,
            },
            &[],
        );
        assert_eq!(month_snap.period_label, "November 2026");
        assert_eq!(month_snap.buckets.len(), 4);
        assert!(month_snap.can_step_prev);
        assert!(!month_snap.can_step_next);
        // The period buttons step through the periods the sample has.
        assert_eq!(dataset.period_offsets(DashboardGranularity::Week), (-2, 1));
        assert_eq!(dataset.period_offsets(DashboardGranularity::Month), (-1, 0));
        assert!(!dataset.is_out_of_date());
    }
}
