//! Per-project work queue domain model, intake rules, and mocked issue backlogs.

use std::collections::{BTreeMap, BTreeSet};

use factory_types::{
    GITHUB_ISSUE_SOURCE, IntakeId, IntakeRoute, ProjectIntakes, ProjectSourceId, WorkKey, WorkKind,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_module_api::issues::{
    DEFAULT_TRUSTED_AUTHORS, Issue, IssueFilterClause, IssueFilterQualifier, IssueList,
    effective_clauses, issue_reference, normalize_handle, standard,
};

/// Display mode for the project work queue canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkQueueViewMode {
    #[default]
    Board,
    List,
}

impl WorkQueueViewMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Board => "Board",
            Self::List => "List",
        }
    }
}

/// Lifecycle column for an issue tracked in a project's work queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkQueueStage {
    ReadyForAgents,
    InProgress,
    NeedsYou,
    /// Unattended run paused before step 1 because a required secret or manager needs setup/unlock.
    NeedsSetup,
    /// Done: by a Bruk run, or in the tracker ([`WorkQueueItem::completed_at`]). Saved queues
    /// name it `done_this_week`, from when it showed only the week's runs.
    DoneThisWeek,
}

impl WorkQueueStage {
    pub const ALL: &'static [Self] = &[
        Self::ReadyForAgents,
        Self::InProgress,
        Self::NeedsYou,
        Self::NeedsSetup,
        Self::DoneThisWeek,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadyForAgents => "Ready for agents",
            Self::InProgress => "In progress",
            Self::NeedsYou => "Needs you",
            Self::NeedsSetup => "Needs setup",
            Self::DoneThisWeek => "Done",
        }
    }
}

/// Maps one or more filter clauses (label, assignee, author, milestone, etc.) to a target
/// workflow during intake triage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeRule {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub clauses: Vec<IssueFilterClause>,
    pub workflow_name: String,
}

impl IntakeRule {
    pub fn by_label(label: impl Into<String>, workflow_name: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            clauses: vec![IssueFilterClause::label(&label)],
            label,
            workflow_name: workflow_name.into(),
        }
    }

    pub fn by_assignee(assignee: impl Into<String>, workflow_name: impl Into<String>) -> Self {
        let assignee = normalize_handle(&assignee.into());
        Self {
            label: String::new(),
            clauses: vec![IssueFilterClause::standard(
                standard::ASSIGNEE,
                assignee,
                false,
            )],
            workflow_name: workflow_name.into(),
        }
    }

    pub fn with_clauses(clauses: Vec<IssueFilterClause>, workflow_name: impl Into<String>) -> Self {
        let label = if clauses.len() == 1 && clauses[0].is_label() {
            clauses[0].value.clone()
        } else {
            String::new()
        };
        Self {
            label,
            clauses,
            workflow_name: workflow_name.into(),
        }
    }

    /// Returns the effective filter clauses evaluated by this rule.
    pub fn effective_clauses(&self) -> Vec<IssueFilterClause> {
        if !self.clauses.is_empty() {
            self.clauses.clone()
        } else if !self.label.trim().is_empty() {
            vec![IssueFilterClause::label(self.label.trim())]
        } else {
            Vec::new()
        }
    }

    /// Evaluates whether all clauses of this rule match `issue`.
    pub fn matches_issue(&self, issue: &Issue) -> bool {
        let clauses = self.effective_clauses();
        if clauses.is_empty() {
            return false;
        }
        clauses
            .iter()
            .all(|clause| clause.matches(issue) == Some(true))
    }

    /// Short matched-rule text shown in the Work Queue inspector. `qualifiers` are the issue
    /// source's, for how its own qualifiers read.
    pub fn matched_rule_text(&self, qualifiers: &[IssueFilterQualifier]) -> String {
        let clauses = self.effective_clauses();
        if clauses.len() == 1 && clauses[0].is_label() {
            format!("label {} → {}", clauses[0].value, self.workflow_name)
        } else {
            let summary = clauses
                .iter()
                .map(|clause| clause.summary_in(qualifiers))
                .collect::<Vec<_>>()
                .join(" and ");
            format!("{summary} → {}", self.workflow_name)
        }
    }
}

/// Sidebar summary of a workflow available inside a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorkflowSummary {
    pub name: String,
    #[serde(default)]
    pub has_failed_run: bool,
}

/// How the workflow run of a work queue item ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueRunOutcome {
    Succeeded,
    Failed,
    Stopped,
}

/// When Bruk next checks a project's issue source for new issues by itself (BRUK-141).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextIssueCheck {
    /// It doesn't: the project's issues haven't synced yet, its source's module is off, or it's
    /// archived.
    NotScheduled,
    /// A check is running.
    Running,
    /// In this long.
    In(std::time::Duration),
}

/// One issue card in a project's work queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkQueueItem {
    pub work_key: WorkKey,
    /// The source's own name for the issue ([`Issue::key`]), which Bruk names it by: `MKT-12`.
    /// `None` names it `#<number>`, as for an item saved before items had one.
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    pub description: String,
    pub label: String,
    pub workflow_name: String,
    /// Winning intake at assignment time, retained when a run starts.
    pub intake_id: Option<IntakeId>,
    pub matched_rule: String,
    pub stage: WorkQueueStage,
    pub run_number: Option<u32>,
    pub status_text: String,
    pub agent_provider: Option<String>,
    pub issue_url: String,
    /// When the tracker completed the issue (ISO 8601), for an item in Done because its source
    /// returned it completed rather than because a Bruk run finished it. Such an item has no run
    /// or workflow, can't be re-queued, and leaves Done once a complete sync no longer returns it.
    #[serde(default)]
    pub completed_at: Option<String>,
}

/// The number Bruk gave the first ad-hoc run it started from the Work Queue, when it still did;
/// later ones counted up from it. Queues and runs saved then may still have such numbers, which
/// are no issue's: GitHub numbers issues from 1 and never gets near it.
pub const FIRST_AD_HOC_NUMBER: u32 = 1 << 31;

/// Whether `number` is one Bruk gave an ad-hoc run rather than an issue's (see
/// [`FIRST_AD_HOC_NUMBER`]).
pub fn is_ad_hoc_number(number: u32) -> bool {
    number >= FIRST_AD_HOC_NUMBER
}

impl WorkQueueItem {
    /// Whether the item is in Done because the tracker completed its issue, not a Bruk run
    /// ([`WorkQueueItem::completed_at`]).
    pub fn completed_in_tracker(&self) -> bool {
        self.completed_at.is_some()
    }

    /// How the item is named on its card: its source's key (`MKT-12`), or else `#42`.
    pub fn reference(&self) -> String {
        issue_reference(self.work_key.number, self.key.as_deref())
    }

    /// Whether this is an ad-hoc run a queue saved before they went, rather than an issue.
    fn is_saved_ad_hoc_run(&self) -> bool {
        let launched_ad_hoc = self.matched_rule.starts_with("ad-hoc →")
            || self.description.starts_with("Ad-hoc run launched");
        is_ad_hoc_number(self.work_key.number) || (self.label == "ad-hoc" && launched_ad_hoc)
    }
}

/// An open issue in the tracker that currently does not match intake rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmatchedIssue {
    pub work_key: WorkKey,
    /// As [`WorkQueueItem::key`].
    #[serde(default)]
    pub key: Option<String>,
    pub title: String,
    pub labels: Vec<String>,
    pub reason: String,
}

impl UnmatchedIssue {
    /// How the issue is named in Unmatched: as [`WorkQueueItem::reference`].
    pub fn reference(&self) -> String {
        issue_reference(self.work_key.number, self.key.as_deref())
    }
}

/// Errors produced by work queue mutations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WorkQueueError {
    #[error("issue #{0} was not found in the work queue")]
    IssueNotFound(u32),
    #[error("no queued issues are ready to start")]
    NoQueuedIssues,
    /// The issue, as Bruk names it ([`WorkQueueItem::reference`]).
    #[error("issue {0} cannot be started from its current stage")]
    InvalidStageTransition(String),
    #[error("workflow name cannot be empty")]
    EmptyWorkflowName,
    /// The issue, as Bruk names it ([`WorkQueueItem::reference`]).
    #[error("issue {0} was completed in the tracker")]
    IssueCompleted(String),
}

/// Summary returned after applying a project's issues, as its issue source listed them, to a
/// [`ProjectWorkQueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeDiff {
    /// The open issues listed, leaving out those the tracker completed.
    pub total_open: usize,
    pub newly_queued: Vec<WorkKey>,
    pub ready_count: usize,
    pub unmatched_count: usize,
}

/// Complete work queue state for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorkQueue {
    pub project_name: String,
    pub tracker_name: String,
    pub repo_slug: String,
    #[serde(default)]
    pub intake_filters: Vec<IssueFilterClause>,
    pub intake_rules: Vec<IntakeRule>,
    pub fallback_workflow: String,
    pub workflows: Vec<ProjectWorkflowSummary>,
    pub items: Vec<WorkQueueItem>,
    pub unmatched_issues: Vec<UnmatchedIssue>,
    pub max_agent_slots: u32,
    pub next_run_number: u32,
    sync_backlog: Vec<WorkQueueItem>,
    #[serde(default)]
    issue_labels: BTreeMap<WorkKey, Vec<String>>,
    issue_snapshots: BTreeMap<WorkKey, Issue>,
    #[serde(default)]
    unmatched_details: BTreeMap<WorkKey, (String, String)>,
    #[serde(default)]
    skipped_work: BTreeSet<WorkKey>,
    /// Issues people queued themselves from Unmatched. Syncs keep them queued even when they
    /// don't pass the intake filters or come from an author the project doesn't trust.
    #[serde(default)]
    manually_queued_work: BTreeSet<WorkKey>,
    /// Whether only issues from authors the source trusts (on GitHub, the repository's owner,
    /// members and collaborators) are queued. Anyone else's issues wait in Unmatched, where people
    /// can still queue them.
    #[serde(default = "trusted_authors_only_by_default")]
    pub trusted_authors_only: bool,
    /// The filter qualifiers of the project's issue source, for how clauses read in summaries and
    /// reasons. Not saved: set from the source whenever the project's settings are applied.
    #[serde(skip)]
    pub qualifiers: Vec<IssueFilterQualifier>,
    /// What the project's issue source calls the authors it trusts (`"members and
    /// collaborators"`), for why anyone else's issues wait in Unmatched; blank for
    /// [`DEFAULT_TRUSTED_AUTHORS`]. Not saved: set from the source whenever the project's settings
    /// are applied.
    #[serde(skip)]
    pub trusted_authors: String,
}

fn trusted_authors_only_by_default() -> bool {
    true
}

fn sample_issue(number: u32) -> WorkKey {
    WorkKey::new(
        ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
        WorkKind::Issue,
        number,
    )
}

/// One listing only describes a single number space within a project.
#[derive(Clone, Copy)]
struct ListingScope<'a> {
    source_id: &'a ProjectSourceId,
    kind: WorkKind,
}

impl ListingScope<'_> {
    fn key(self, number: u32) -> WorkKey {
        WorkKey::new(self.source_id.clone(), self.kind, number)
    }

    fn contains(self, key: &WorkKey) -> bool {
        key.source_id == *self.source_id && key.kind == self.kind
    }
}

impl ProjectWorkQueue {
    /// Clean empty work queue for a real project with no fake issues or rules.
    pub fn empty(project_name: &str) -> Self {
        Self {
            project_name: project_name.to_owned(),
            tracker_name: String::new(),
            repo_slug: String::new(),
            intake_filters: Vec::new(),
            intake_rules: Vec::new(),
            fallback_workflow: String::new(),
            workflows: Vec::new(),
            items: Vec::new(),
            unmatched_issues: Vec::new(),
            max_agent_slots: 2,
            next_run_number: 1,
            sync_backlog: Vec::new(),
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            trusted_authors_only: true,
            qualifiers: Vec::new(),
            trusted_authors: String::new(),
        }
    }

    /// Builds a mocked work queue tailored to `project_name`.
    ///
    /// `"api-gateway"` matches the `04 WorkQueue.png` reference mockup verbatim;
    /// other sample and user-registered projects receive tailored mocked queues.
    pub fn for_project(project_name: &str) -> Self {
        match project_name {
            "api-gateway" => Self::sample_api_gateway(),
            "marketing-site" => Self::sample_marketing_site(),
            "mobile-app" => Self::sample_mobile_app(),
            other => Self::sample_generic(other),
        }
    }

    /// Reference fixture for `api-gateway` matching `04 WorkQueue.png`.
    pub fn sample_api_gateway() -> Self {
        let slug = "acme/api-gateway";
        let url = |num: u32| format!("https://github.com/{slug}/issues/{num}");

        Self {
            project_name: "api-gateway".to_owned(),
            tracker_name: "GitHub Issues".to_owned(),
            repo_slug: slug.to_owned(),
            intake_filters: vec![IssueFilterClause::label("agent-ready")],
            intake_rules: vec![
                IntakeRule::by_label("bug", "Fix issue"),
                IntakeRule::by_label("docs", "Docs refresh"),
            ],
            fallback_workflow: "Triage new issues".to_owned(),
            workflows: vec![
                ProjectWorkflowSummary {
                    name: "Release prep".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Fix issue".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Triage new issues".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Dependency upgrade".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Docs refresh".to_owned(),
                    has_failed_run: true,
                },
            ],
            items: vec![
                WorkQueueItem {
                    work_key: sample_issue(331),
                    key: None,
                    title: "Add request ID to error responses".to_owned(),
                    description: "Error bodies should include the X-Request-Id we already log, so support can match reports to traces.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Next in queue".to_owned(),
                    agent_provider: None,
                    issue_url: url(331),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(334),
                    key: None,
                    title: "Retry once on 503 from the auth service".to_owned(),
                    description: "Transient 503 responses from the upstream auth service should be retried once with a short jittered backoff before surfacing 502 to callers.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Queued".to_owned(),
                    agent_provider: None,
                    issue_url: url(334),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(329),
                    key: None,
                    title: "Document the rate-limit headers".to_owned(),
                    description: "Add X-RateLimit-Limit, X-RateLimit-Remaining, and Retry-After examples to the OpenAPI spec and developer guide.".to_owned(),
                    label: "docs".to_owned(),
                    workflow_name: "Docs refresh".to_owned(),
                    intake_id: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Queued".to_owned(),
                    agent_provider: None,
                    issue_url: url(329),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(325),
                    key: None,
                    title: "Move CI to Node 24".to_owned(),
                    description: "Update GitHub Actions workflows, Dockerfile base image, and package engines from Node 20 LTS to Node 24.".to_owned(),
                    label: "chore".to_owned(),
                    workflow_name: "Dependency upgrade".to_owned(),
                    intake_id: None,
                    matched_rule: "manual override → Dependency upgrade".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_number: Some(44),
                    status_text: "Codex · loop attempt 1 of 3".to_owned(),
                    agent_provider: Some("Codex".to_owned()),
                    issue_url: url(325),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(322),
                    key: None,
                    title: "Expose rate-limit headers".to_owned(),
                    description: "Forward Redis token bucket quota headers on all public gateway routes and add integration coverage.".to_owned(),
                    label: "feature".to_owned(),
                    workflow_name: "Triage new issues".to_owned(),
                    intake_id: None,
                    matched_rule: "fallback → Triage new issues".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_number: Some(43),
                    status_text: "Claude · step 2 of 4".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(322),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(318),
                    key: None,
                    title: "Flaky session refresh test".to_owned(),
                    description: "Stabilize the concurrent token refresh integration test by replacing wall-clock sleeps with deterministic clock ticks.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::NeedsYou,
                    run_number: Some(41),
                    status_text: "Review gate".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(318),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(310),
                    key: None,
                    title: "Return 429 instead of 500 on burst".to_owned(),
                    description: "Map Redis limiter rejections cleanly to HTTP 429 with a Retry-After header instead of propagating an unhandled 500.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::DoneThisWeek,
                    run_number: Some(38),
                    status_text: "PR merged · issue closed".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(310),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(307),
                    key: None,
                    title: "Typo in auth error message".to_owned(),
                    description: "Fix spelling of 'unauthorized' in JWT verification middleware error payloads.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::DoneThisWeek,
                    run_number: Some(35),
                    status_text: "PR merged · issue closed".to_owned(),
                    agent_provider: Some("Codex".to_owned()),
                    issue_url: url(307),
                    completed_at: None,
                },
            ],
            unmatched_issues: vec![
                UnmatchedIssue {
                    work_key: sample_issue(338),
                    key: None,
                    title: "Evaluate Envoy vs custom Rust ingress proxy".to_owned(),
                    labels: vec!["rfc".to_owned(), "architecture".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(336),
                    key: None,
                    title: "Add per-tenant circuit breaker metrics".to_owned(),
                    labels: vec!["feature".to_owned(), "observability".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(333),
                    key: None,
                    title: "Investigate occasional TLS handshake spike in eu-west".to_owned(),
                    labels: vec!["investigation".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(330),
                    key: None,
                    title: "Support multiple JWKS signing keys during rotation".to_owned(),
                    labels: vec!["security".to_owned(), "needs-design".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(328),
                    key: None,
                    title: "Audit deprecated v1 billing routes for removal".to_owned(),
                    labels: vec!["chore".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(326),
                    key: None,
                    title: "Benchmark gzip vs zstd response compression".to_owned(),
                    labels: vec!["perf".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(324),
                    key: None,
                    title: "Clarify SLA wording in partner webhook docs".to_owned(),
                    labels: vec!["docs".to_owned(), "needs-pm".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(320),
                    key: None,
                    title: "Migrate staging Redis cluster to Valkey 8".to_owned(),
                    labels: vec!["infra".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(319),
                    key: None,
                    title: "Draft Q4 API deprecation schedule".to_owned(),
                    labels: vec!["planning".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
            ],
            max_agent_slots: 2,
            next_run_number: 45,
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            trusted_authors_only: true,
            qualifiers: Vec::new(),
            trusted_authors: String::new(),
            sync_backlog: vec![
                WorkQueueItem {
                    work_key: sample_issue(340),
                    key: None,
                    title: "Propagate traceparent header to downstream gRPC calls".to_owned(),
                    description: "Ensure incoming W3C traceparent headers are forwarded on gRPC metadata so spans link across services.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Queued".to_owned(),
                    agent_provider: None,
                    issue_url: url(340),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(342),
                    key: None,
                    title: "Document webhook signature verification examples".to_owned(),
                    description: "Add Rust, TypeScript, and Go verification snippets to the webhook docs.".to_owned(),
                    label: "docs".to_owned(),
                    workflow_name: "Docs refresh".to_owned(),
                    intake_id: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Queued".to_owned(),
                    agent_provider: None,
                    issue_url: url(342),
                    completed_at: None,
                },
            ],
        }
    }

    fn sample_marketing_site() -> Self {
        let slug = "acme/marketing-site";
        let url = |num: u32| format!("https://github.com/{slug}/issues/{num}");

        Self {
            project_name: "marketing-site".to_owned(),
            tracker_name: "GitHub Issues".to_owned(),
            repo_slug: slug.to_owned(),
            intake_filters: vec![IssueFilterClause::label("agent-ready")],
            intake_rules: vec![
                IntakeRule::by_label("bug", "Fix issue"),
                IntakeRule::by_label("docs", "Docs refresh"),
            ],
            fallback_workflow: "Triage new issues".to_owned(),
            workflows: vec![
                ProjectWorkflowSummary {
                    name: "Fix issue".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Docs refresh".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Triage new issues".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Release prep".to_owned(),
                    has_failed_run: false,
                },
            ],
            items: vec![
                WorkQueueItem {
                    work_key: sample_issue(118),
                    key: None,
                    title: "Preload hero font to fix mobile LCP regression".to_owned(),
                    description: "Add font preload links and subset latin glyphs so mobile LCP returns under 1.8s.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Next in queue".to_owned(),
                    agent_provider: None,
                    issue_url: url(118),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(115),
                    key: None,
                    title: "Update enterprise pricing FAQ copy".to_owned(),
                    description: "Refresh annual billing FAQ answers and add SOC2 Type II compliance note.".to_owned(),
                    label: "docs".to_owned(),
                    workflow_name: "Docs refresh".to_owned(),
                    intake_id: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_number: Some(21),
                    status_text: "Claude · step 3 of 4".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(115),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(112),
                    key: None,
                    title: "Fix broken changelog RSS timestamps".to_owned(),
                    description: "Emit RFC 2822 dates in the generated changelog RSS feed.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::DoneThisWeek,
                    run_number: Some(19),
                    status_text: "PR merged · issue closed".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(112),
                    completed_at: None,
                },
            ],
            unmatched_issues: vec![
                UnmatchedIssue {
                    work_key: sample_issue(121),
                    key: None,
                    title: "Explore interactive pricing calculator redesign".to_owned(),
                    labels: vec!["design".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
                UnmatchedIssue {
                    work_key: sample_issue(119),
                    key: None,
                    title: "Add Japanese localization scaffolding".to_owned(),
                    labels: vec!["i18n".to_owned()],
                    reason: "Missing label agent-ready".to_owned(),
                },
            ],
            max_agent_slots: 2,
            next_run_number: 22,
            sync_backlog: Vec::new(),
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            trusted_authors_only: true,
            qualifiers: Vec::new(),
            trusted_authors: String::new(),
        }
    }

    fn sample_mobile_app() -> Self {
        let slug = "acme/mobile-app";
        let url = |num: u32| format!("https://linear.app/acme/issue/MOB-{num}");

        Self {
            project_name: "mobile-app".to_owned(),
            tracker_name: "Linear".to_owned(),
            repo_slug: slug.to_owned(),
            intake_filters: vec![IssueFilterClause::label("agent-ready")],
            intake_rules: vec![
                IntakeRule::by_label("bug", "Fix issue"),
                IntakeRule::by_label("docs", "Docs refresh"),
            ],
            fallback_workflow: "Triage new issues".to_owned(),
            workflows: vec![
                ProjectWorkflowSummary {
                    name: "Fix issue".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Triage new issues".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Dependency upgrade".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Release prep".to_owned(),
                    has_failed_run: false,
                },
            ],
            items: vec![
                WorkQueueItem {
                    work_key: sample_issue(204),
                    key: None,
                    title: "Fix crash when opening push notification from cold start".to_owned(),
                    description: "Guard deep-link router initialization until the auth store finishes hydrating.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_number: None,
                    status_text: "Next in queue".to_owned(),
                    agent_provider: None,
                    issue_url: url(204),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(201),
                    key: None,
                    title: "Match splash screen background in dark mode".to_owned(),
                    description: "Avoid brief white flash on launch when macOS/iOS dark appearance is active.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::NeedsYou,
                    run_number: Some(14),
                    status_text: "Review gate".to_owned(),
                    agent_provider: Some("Codex".to_owned()),
                    issue_url: url(201),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(196),
                    key: None,
                    title: "Cache timeline avatars offline".to_owned(),
                    description: "Persist decoded avatar thumbnails in the local disk cache with 7-day eviction.".to_owned(),
                    label: "feature".to_owned(),
                    workflow_name: "Triage new issues".to_owned(),
                    intake_id: None,
                    matched_rule: "fallback → Triage new issues".to_owned(),
                    stage: WorkQueueStage::DoneThisWeek,
                    run_number: Some(11),
                    status_text: "PR merged · issue closed".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(196),
                    completed_at: None,
                },
            ],
            unmatched_issues: vec![UnmatchedIssue {
                work_key: sample_issue(209),
                key: None,
                title: "Prototype watchOS companion complication".to_owned(),
                labels: vec!["idea".to_owned()],
                reason: "Missing label agent-ready".to_owned(),
            }],
            max_agent_slots: 2,
            next_run_number: 15,
            sync_backlog: Vec::new(),
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            trusted_authors_only: true,
            qualifiers: Vec::new(),
            trusted_authors: String::new(),
        }
    }

    fn sample_generic(project_name: &str) -> Self {
        let slug = format!("acme/{project_name}");
        let issue_url = format!("https://github.com/{slug}/issues/12");

        Self {
            project_name: project_name.to_owned(),
            tracker_name: "GitHub Issues".to_owned(),
            repo_slug: slug,
            intake_filters: vec![IssueFilterClause::label("agent-ready")],
            intake_rules: vec![
                IntakeRule::by_label("bug", "Fix issue"),
                IntakeRule::by_label("docs", "Docs refresh"),
            ],
            fallback_workflow: "Triage new issues".to_owned(),
            workflows: vec![
                ProjectWorkflowSummary {
                    name: "Fix issue".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Triage new issues".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Docs refresh".to_owned(),
                    has_failed_run: false,
                },
                ProjectWorkflowSummary {
                    name: "Release prep".to_owned(),
                    has_failed_run: false,
                },
            ],
            items: vec![WorkQueueItem {
                work_key: sample_issue(12),
                key: None,
                title: format!("Add health-check telemetry for {project_name}"),
                description: "Expose structured liveness and readiness status checks with request correlation IDs.".to_owned(),
                label: "feature".to_owned(),
                workflow_name: "Triage new issues".to_owned(),
                intake_id: None,
                matched_rule: "fallback → Triage new issues".to_owned(),
                stage: WorkQueueStage::ReadyForAgents,
                run_number: None,
                status_text: "Next in queue".to_owned(),
                agent_provider: None,
                issue_url,
                completed_at: None,
            }],
            unmatched_issues: vec![UnmatchedIssue {
                work_key: sample_issue(15),
                key: None,
                title: "Review deployment checklist".to_owned(),
                labels: vec!["ops".to_owned()],
                reason: "Missing label agent-ready".to_owned(),
            }],
            max_agent_slots: 2,
            next_run_number: 1,
            sync_backlog: Vec::new(),
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            trusted_authors_only: true,
            qualifiers: Vec::new(),
            trusted_authors: String::new(),
        }
    }

    /// Returns items currently in `stage`, preserving queue order.
    pub fn items_in_stage(&self, stage: WorkQueueStage) -> Vec<&WorkQueueItem> {
        self.items
            .iter()
            .filter(|item| item.stage == stage)
            .collect()
    }

    /// Count of items in `stage`.
    pub fn stage_count(&self, stage: WorkQueueStage) -> usize {
        self.items.iter().filter(|item| item.stage == stage).count()
    }

    /// Active count shown in the sidebar badge (`Ready for agents` + `In progress`).
    pub fn active_queue_count(&self) -> usize {
        self.stage_count(WorkQueueStage::ReadyForAgents)
            + self.stage_count(WorkQueueStage::InProgress)
    }

    /// Short tracker label for the sidebar badge: the issue source's name without a trailing
    /// `Issues` (`GitHub` for GitHub Issues, `It's a Plan` for It's a Plan), or empty before
    /// any sync.
    pub fn tracker_short_label(&self) -> String {
        let name = self.tracker_name.trim();
        name.strip_suffix(" Issues")
            .map_or(name, str::trim_end)
            .to_owned()
    }

    /// How many runs the project has had, shown beside the sidebar `Run history` entry: runs are
    /// numbered from 1 in the order they start, so the last number handed out.
    pub fn total_run_count(&self) -> u32 {
        self.next_run_number.saturating_sub(1)
    }

    /// Notes that the project's latest run, wherever it was started from, is run `run_number`,
    /// so [`Self::total_run_count`] counts the runs up to it and no number the queue handed out
    /// to a run that never started.
    pub fn record_latest_run_number(&mut self, run_number: u32) {
        self.next_run_number = run_number.saturating_add(1);
    }

    /// Number of currently executing agent runs.
    pub fn busy_slots(&self) -> usize {
        self.stage_count(WorkQueueStage::InProgress)
    }

    /// Number of issues waiting in `Ready for agents`.
    pub fn waiting_count(&self) -> usize {
        self.stage_count(WorkQueueStage::ReadyForAgents)
    }

    /// Footer label shown at the bottom of the sidebar (`2 of 2 busy · 3 waiting`).
    pub fn agent_slots_summary(&self) -> String {
        format!(
            "{} of {} busy · {} waiting",
            self.busy_slots(),
            self.max_agent_slots,
            self.waiting_count()
        )
    }

    /// 1-based queue position `(pos, total)` if `key` is in `ReadyForAgents`.
    pub fn queue_position(&self, key: &WorkKey) -> Option<(usize, usize)> {
        let ready = self.items_in_stage(WorkQueueStage::ReadyForAgents);
        let total = ready.len();
        ready
            .iter()
            .position(|item| item.work_key == *key)
            .map(|idx| (idx + 1, total))
    }

    /// When a queued issue that can start does, as its inspector says it: `auto_start` is
    /// whether the project starts matching work by itself, and `next_check` when Bruk next checks
    /// its issue source for new issues, which starts what it can.
    pub fn starts_label(&self, auto_start: bool, next_check: NextIssueCheck) -> String {
        if !auto_start {
            return "When you press Start Now".to_owned();
        }
        if self.busy_slots() >= self.max_agent_slots as usize {
            return "When a run finishes".to_owned();
        }
        match next_check {
            NextIssueCheck::NotScheduled => "When you press Start Now".to_owned(),
            NextIssueCheck::Running => "At the next check (checking now)".to_owned(),
            NextIssueCheck::In(wait) => {
                let minutes = wait.as_secs().div_ceil(60).max(1);
                format!("At the next check (in {minutes} min)")
            }
        }
    }

    /// Active run count for a sidebar workflow entry.
    pub fn running_count_for_workflow(&self, workflow_name: &str) -> usize {
        self.items
            .iter()
            .filter(|item| {
                item.workflow_name == workflow_name
                    && matches!(
                        item.stage,
                        WorkQueueStage::InProgress | WorkQueueStage::NeedsYou
                    )
            })
            .count()
    }

    pub fn work_item(&self, key: &WorkKey) -> Option<&WorkQueueItem> {
        self.items.iter().find(|item| item.work_key == *key)
    }

    pub fn work_item_mut(&mut self, key: &WorkKey) -> Option<&mut WorkQueueItem> {
        self.items.iter_mut().find(|item| item.work_key == *key)
    }

    pub fn snapshot(&self, key: &WorkKey) -> Option<&Issue> {
        self.issue_snapshots.get(key)
    }

    /// Default issue selected when opening the queue.
    pub fn default_selected_issue(&self) -> Option<WorkKey> {
        for stage in WorkQueueStage::ALL {
            if let Some(item) = self.items.iter().find(|item| item.stage == *stage) {
                return Some(item.work_key.clone());
            }
        }
        None
    }

    /// Resolves `(workflow_name, matched_rule)` for a given issue label.
    pub fn match_workflow_for_label(&self, label: &str) -> (String, String) {
        self.match_workflow_for_labels(&[label.to_owned()])
            .unwrap_or_else(|| {
                let fallback = if self.fallback_workflow.trim().is_empty() {
                    "Unassigned".to_owned()
                } else {
                    self.fallback_workflow.clone()
                };
                let rule = if self.fallback_workflow.trim().is_empty() {
                    "no workflow rule".to_owned()
                } else {
                    format!("fallback → {fallback}")
                };
                (fallback, rule)
            })
    }

    /// Returns all active project-level intake filter clauses.
    pub fn effective_intake_filter_clauses(&self) -> Vec<IssueFilterClause> {
        effective_clauses(&self.intake_filters)
    }

    /// What the project's issue source calls the authors it trusts: [`Self::trusted_authors`],
    /// or [`DEFAULT_TRUSTED_AUTHORS`] while that's blank.
    pub fn trusted_authors_phrase(&self) -> &str {
        match self.trusted_authors.trim() {
            "" => DEFAULT_TRUSTED_AUTHORS,
            phrase => phrase,
        }
    }

    /// Evaluates project-level intake filters against `issue`.
    ///
    /// Returns `None` when `issue` passes all filters (or when `server_filtered` already satisfied
    /// server-side clauses), or `Some(reason)` describing why it doesn't: an author the project
    /// doesn't trust, or the first failing clause.
    fn first_intake_filter_failure(&self, issue: &Issue, server_filtered: bool) -> Option<String> {
        if self.trusted_authors_only && !issue.author_trusted {
            let trusted = self.trusted_authors_phrase();
            return Some(match issue.author.as_deref() {
                Some(author) => format!("Opened by @{author}, not one of the project's {trusted}"),
                None => format!("Opened by someone not among the project's {trusted}"),
            });
        }
        for clause in self.effective_intake_filter_clauses() {
            match clause.matches(issue) {
                Some(true) => {}
                Some(false) => return Some(clause.mismatch_reason_in(&self.qualifiers)),
                None => {
                    if !server_filtered {
                        return Some(clause.mismatch_reason_in(&self.qualifiers));
                    }
                }
            }
        }
        None
    }

    /// Resolves `(workflow_name, matched_rule)` against a list of issue labels.
    ///
    /// Returns `None` when specific intake rules are configured without a fallback workflow
    /// and none of `labels` matches any rule.
    pub fn match_workflow_for_labels(&self, labels: &[String]) -> Option<(String, String)> {
        let synthetic = Issue::new(0, "", "").with_labels(labels.iter().cloned());
        self.match_workflow_for_issue(&synthetic)
    }

    /// Resolves `(workflow_name, matched_rule)` against a full [`Issue`] (labels, assignees,
    /// author, milestone, title/body text, comments, dates, exclusions, etc.).
    pub fn match_workflow_for_issue(&self, issue: &Issue) -> Option<(String, String)> {
        for rule in &self.intake_rules {
            if rule.matches_issue(issue) {
                return Some((
                    rule.workflow_name.clone(),
                    rule.matched_rule_text(&self.qualifiers),
                ));
            }
        }
        let fallback = self.fallback_workflow.trim();
        if !fallback.is_empty() {
            return Some((fallback.to_owned(), format!("fallback → {fallback}")));
        }
        if self.intake_rules.is_empty() {
            return Some((
                "Unassigned".to_owned(),
                "no workflow rule (assign in inspector)".to_owned(),
            ));
        }
        None
    }

    /// Picks the most descriptive primary badge for an issue card.
    fn pick_primary_badge(&self, issue: &Issue) -> String {
        for rule in &self.intake_rules {
            if rule.matches_issue(issue) {
                let clauses = rule.effective_clauses();
                if let Some(first) = clauses.first() {
                    match first.qualifier.as_str() {
                        standard::LABEL if !first.negated => {
                            if let Some(matched) = issue
                                .labels
                                .iter()
                                .find(|label| label.eq_ignore_ascii_case(&first.value))
                            {
                                return matched.clone();
                            }
                        }
                        standard::ASSIGNEE if !first.negated => {
                            let target = normalize_handle(&first.value);
                            if let Some(matched) = issue.assignees.iter().find(|a| {
                                target == "*" || normalize_handle(a).eq_ignore_ascii_case(&target)
                            }) {
                                return format!("@{matched}");
                            }
                        }
                        _ => {}
                    }
                }
                break;
            }
        }
        if let Some(other) = issue.labels.iter().find(|label| {
            !self
                .intake_filters
                .iter()
                .any(|f| f.is_label() && f.value.eq_ignore_ascii_case(label))
        }) {
            return other.clone();
        }
        if let Some(assignee) = issue.assignees.first() {
            return format!("@{assignee}");
        }
        issue
            .labels
            .first()
            .cloned()
            .unwrap_or_else(|| "issue".to_owned())
    }

    /// Applies the issues the project's issue source listed, `tracker_name` being the source's
    /// name (`"GitHub Issues"`): its open issues, and those it returned completed, which show
    /// in Done. An incomplete list removes nothing from Ready for agents or Done, since an issue
    /// it lacks may only be past where the source stopped reading.
    pub fn apply_issue_list(
        &mut self,
        source_id: &ProjectSourceId,
        kind: WorkKind,
        tracker_name: &str,
        list: &IssueList,
    ) -> IntakeDiff {
        let tracker = tracker_name.trim();
        if !tracker.is_empty() {
            self.tracker_name = tracker.to_owned();
        }
        self.apply_issues_internal(
            ListingScope { source_id, kind },
            &list.source_label,
            &list.issues,
            list.server_filtered,
            list.complete,
        )
    }

    /// Applies issues to this work queue, taking the open ones among them to be every open
    /// issue, and showing those the tracker completed ([`Issue::completed_at`]) in Done.
    ///
    /// Preserves in-flight items (`InProgress`, `NeedsYou`, `DoneThisWeek`),
    /// manual workflow overrides, and explicitly skipped work while reconciling
    /// `ReadyForAgents` and `unmatched_issues` against the current intake filters and rules.
    pub fn apply_issues(&mut self, source_label: &str, issues: &[Issue]) -> IntakeDiff {
        self.apply_issues_internal(
            ListingScope {
                source_id: &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
                kind: WorkKind::Issue,
            },
            source_label,
            issues,
            false,
            true,
        )
    }

    fn apply_issues_internal(
        &mut self,
        scope: ListingScope<'_>,
        source_label: &str,
        issues: &[Issue],
        server_filtered: bool,
        complete: bool,
    ) -> IntakeDiff {
        let label = source_label.trim();
        if !label.is_empty() {
            self.repo_slug = label.to_owned();
        }
        let (completed, open): (Vec<&Issue>, Vec<&Issue>) =
            issues.iter().partition(|issue| issue.is_completed());
        self.apply_completed_issues(scope, &completed, server_filtered, complete);

        // Remove ReadyForAgents tracker items that were closed in the tracker (or no longer
        // match a server-side search filter), keeping already-active work. Only a complete list
        // shows that: an issue missing from a truncated one may still be open.
        if complete {
            let open_numbers: BTreeSet<u32> = open.iter().map(|i| i.number).collect();
            self.items.retain(|item| {
                item.stage != WorkQueueStage::ReadyForAgents
                    || !scope.contains(&item.work_key)
                    || open_numbers.contains(&item.work_key.number)
            });
        }
        let items = &self.items;
        self.manually_queued_work
            .retain(|key| items.iter().any(|item| item.work_key == *key));

        let mut next_unmatched = std::mem::take(&mut self.unmatched_issues);
        next_unmatched.retain(|item| !scope.contains(&item.work_key));
        let mut newly_queued = Vec::new();

        for issue in open {
            let work_key = scope.key(issue.number);
            // An issue the tracker completed that's open again goes through intake afresh.
            if let Some(idx) = self
                .items
                .iter()
                .position(|item| item.work_key == work_key && item.completed_in_tracker())
            {
                self.items.remove(idx);
            }
            self.issue_labels
                .insert(work_key.clone(), issue.labels.clone());
            self.issue_snapshots.insert(work_key.clone(), issue.clone());
            let description = if issue.body.trim().is_empty() {
                "No description provided.".to_owned()
            } else {
                issue.body.clone()
            };
            let primary_badge = self.pick_primary_badge(issue);

            // Check if this issue is already tracked in `self.items`.
            if let Some(existing_idx) = self.items.iter().position(|item| item.work_key == work_key)
            {
                let stage = self.items[existing_idx].stage;
                let is_manual = self.queued_by_hand(&self.items[existing_idx]);

                self.items[existing_idx].key = issue.key.clone();
                self.items[existing_idx].title = issue.title.clone();
                if !is_manual || !issue.body.trim().is_empty() {
                    self.items[existing_idx].description = description.clone();
                }
                self.items[existing_idx].issue_url = issue.url.clone();
                self.items[existing_idx].label = primary_badge;

                if stage == WorkQueueStage::ReadyForAgents && !is_manual {
                    if let Some(reason) = self.first_intake_filter_failure(issue, server_filtered) {
                        self.items.remove(existing_idx);
                        self.unmatched_details
                            .insert(work_key.clone(), (description, issue.url.clone()));
                        next_unmatched.push(UnmatchedIssue {
                            work_key: work_key.clone(),
                            key: issue.key.clone(),
                            title: issue.title.clone(),
                            labels: issue.labels.clone(),
                            reason,
                        });
                    } else if let Some((workflow_name, matched_rule)) =
                        self.match_workflow_for_issue(issue)
                    {
                        self.items[existing_idx].workflow_name = workflow_name;
                        self.items[existing_idx].matched_rule = matched_rule;
                    } else {
                        self.items.remove(existing_idx);
                        self.unmatched_details
                            .insert(work_key.clone(), (description, issue.url.clone()));
                        next_unmatched.push(UnmatchedIssue {
                            work_key: work_key.clone(),
                            key: issue.key.clone(),
                            title: issue.title.clone(),
                            labels: issue.labels.clone(),
                            reason: "No matching intake rule".to_owned(),
                        });
                    }
                }
                continue;
            }

            // Issue is not in `self.items` yet.
            if self.skipped_work.contains(&work_key) {
                self.unmatched_details
                    .insert(work_key.clone(), (description, issue.url.clone()));
                next_unmatched.push(UnmatchedIssue {
                    work_key: work_key.clone(),
                    key: issue.key.clone(),
                    title: issue.title.clone(),
                    labels: issue.labels.clone(),
                    reason: "Skipped from queue".to_owned(),
                });
                continue;
            }

            if let Some(reason) = self.first_intake_filter_failure(issue, server_filtered) {
                self.unmatched_details
                    .insert(work_key.clone(), (description, issue.url.clone()));
                next_unmatched.push(UnmatchedIssue {
                    work_key: work_key.clone(),
                    key: issue.key.clone(),
                    title: issue.title.clone(),
                    labels: issue.labels.clone(),
                    reason,
                });
                continue;
            }

            let Some((workflow_name, matched_rule)) = self.match_workflow_for_issue(issue) else {
                self.unmatched_details
                    .insert(work_key.clone(), (description, issue.url.clone()));
                next_unmatched.push(UnmatchedIssue {
                    work_key: work_key.clone(),
                    key: issue.key.clone(),
                    title: issue.title.clone(),
                    labels: issue.labels.clone(),
                    reason: "No matching intake rule".to_owned(),
                });
                continue;
            };

            self.unmatched_details.remove(&work_key);
            self.items.push(WorkQueueItem {
                work_key: work_key.clone(),
                key: issue.key.clone(),
                title: issue.title.clone(),
                description,
                label: primary_badge,
                workflow_name,
                intake_id: None,
                matched_rule,
                stage: WorkQueueStage::ReadyForAgents,
                run_number: None,
                status_text: "Queued".to_owned(),
                agent_provider: None,
                issue_url: issue.url.clone(),
                completed_at: None,
            });
            newly_queued.push(work_key);
        }

        self.unmatched_issues = next_unmatched;
        self.refresh_ready_labels();
        self.forget_issues_out_of_sight(scope, issues);

        IntakeDiff {
            total_open: issues.len() - completed.len(),
            newly_queued,
            ready_count: self.stage_count(WorkQueueStage::ReadyForAgents),
            unmatched_count: self.unmatched_issues.len(),
        }
    }

    /// Shows the issues the source returned completed in Done, as completed in the tracker. None
    /// is queued, held in Unmatched or routed by an intake rule. One waiting in Ready for agents
    /// or Needs setup moves to Done. One a run is working on, or that waits on you, keeps its
    /// run, as one closed in GitHub does, and one a Bruk run finished stays as it finished. Any
    /// other shows only if it passes the intake filters, as it had to to become work. A complete
    /// list also takes out of Done what the tracker completed and no longer returns.
    fn apply_completed_issues(
        &mut self,
        scope: ListingScope<'_>,
        completed: &[&Issue],
        server_filtered: bool,
        complete: bool,
    ) {
        let tracker = match self.tracker_name.trim() {
            "" => "the tracker".to_owned(),
            name => name.to_owned(),
        };
        for issue in completed {
            let work_key = scope.key(issue.number);
            let Some(completed_at) = issue.completed_at.clone() else {
                continue;
            };
            // Recorded completed, so nothing starts, re-queues or offers it to run, even while
            // a run it already had keeps going.
            self.issue_labels
                .insert(work_key.clone(), issue.labels.clone());
            self.issue_snapshots
                .insert(work_key.clone(), (*issue).clone());
            self.unmatched_details.remove(&work_key);
            let status_text = completed_status_text(&tracker, &completed_at);
            let description = if issue.body.trim().is_empty() {
                "No description provided.".to_owned()
            } else {
                issue.body.clone()
            };

            if let Some(item) = self.items.iter_mut().find(|item| item.work_key == work_key) {
                let shows_as_completed = match item.stage {
                    WorkQueueStage::ReadyForAgents | WorkQueueStage::NeedsSetup => true,
                    WorkQueueStage::DoneThisWeek => item.completed_in_tracker(),
                    WorkQueueStage::InProgress | WorkQueueStage::NeedsYou => false,
                };
                if shows_as_completed {
                    item.key = issue.key.clone();
                    item.title = issue.title.clone();
                    item.description = description;
                    item.issue_url = issue.url.clone();
                    item.stage = WorkQueueStage::DoneThisWeek;
                    item.run_number = None;
                    item.agent_provider = None;
                    item.status_text = status_text;
                    item.completed_at = Some(completed_at);
                    self.manually_queued_work.remove(&work_key);
                }
                continue;
            }

            if self
                .first_intake_filter_failure(issue, server_filtered)
                .is_some()
            {
                continue;
            }
            let label = self.pick_primary_badge(issue);
            self.items.push(WorkQueueItem {
                work_key: work_key.clone(),
                key: issue.key.clone(),
                title: issue.title.clone(),
                description,
                label,
                workflow_name: String::new(),
                intake_id: None,
                matched_rule: String::new(),
                stage: WorkQueueStage::DoneThisWeek,
                run_number: None,
                status_text,
                agent_provider: None,
                issue_url: issue.url.clone(),
                completed_at: Some(completed_at),
            });
        }

        if complete {
            let returned: BTreeSet<u32> = completed.iter().map(|issue| issue.number).collect();
            self.items.retain(|item| {
                !item.completed_in_tracker()
                    || !scope.contains(&item.work_key)
                    || returned.contains(&item.work_key.number)
            });
        }
    }

    /// Forgets what syncs recorded of issues that neither `issues`, the issues just synced,
    /// nor the queue shows any more (closed, or gone from what GitHub lists), so the record doesn't
    /// grow with every issue the repository ever had. A sync that lists such an issue again
    /// records it again.
    fn forget_issues_out_of_sight(&mut self, scope: ListingScope<'_>, issues: &[Issue]) {
        let in_sight: BTreeSet<WorkKey> = issues
            .iter()
            .map(|issue| scope.key(issue.number))
            .chain(
                self.items
                    .iter()
                    .chain(&self.sync_backlog)
                    .map(|item| item.work_key.clone()),
            )
            .chain(
                self.unmatched_issues
                    .iter()
                    .map(|issue| issue.work_key.clone()),
            )
            .collect();
        self.issue_labels
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.issue_snapshots
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.unmatched_details
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
    }

    /// Plain-text intake rule summary sentence for accessibility and non-rich contexts.
    pub fn intake_summary_sentence(&self) -> String {
        let filters = self.effective_intake_filter_clauses();
        if filters.is_empty()
            && self.intake_rules.is_empty()
            && self.fallback_workflow.trim().is_empty()
        {
            return "No issue source or intake rules configured yet. Connect an issue source in Project Settings or add intake rules.".to_owned();
        }
        let intake_prefix = if filters.is_empty() {
            "All open issues become work.".to_owned()
        } else if filters.len() == 1 && filters[0].is_label() {
            format!("Open issues labeled {} become work.", filters[0].value)
        } else {
            let summary = filters
                .iter()
                .map(|clause| clause.summary_in(&self.qualifiers))
                .collect::<Vec<_>>()
                .join(" and ");
            format!("Open issues matching {summary} become work.")
        };

        let mut parts = Vec::new();
        for (idx, rule) in self.intake_rules.iter().enumerate() {
            let clauses = rule.effective_clauses();
            let subject = if clauses.len() == 1 && clauses[0].is_label() {
                match clauses[0].value.as_str() {
                    "bug" if idx == 0 => "Bugs go to".to_owned(),
                    "bug" => "bugs to".to_owned(),
                    other if idx == 0 => format!("{} go to", capitalize_first(other)),
                    other => format!("{other} to"),
                }
            } else {
                let cond = clauses
                    .iter()
                    .map(|clause| clause.summary_in(&self.qualifiers))
                    .collect::<Vec<_>>()
                    .join(" and ");
                if idx == 0 {
                    format!("{} go to", capitalize_first(&cond))
                } else {
                    format!("{cond} to")
                }
            };
            parts.push(format!("{subject} {}", rule.workflow_name));
        }
        if parts.is_empty() {
            let fallback = if self.fallback_workflow.trim().is_empty() {
                "your default workflow"
            } else {
                self.fallback_workflow.as_str()
            };
            format!("{intake_prefix} Everything goes to {fallback}.")
        } else if self.fallback_workflow.trim().is_empty() {
            format!("{intake_prefix} {}.", parts.join(", "))
        } else {
            format!(
                "{intake_prefix} {}, everything else to {}.",
                parts.join(", "),
                self.fallback_workflow
            )
        }
    }

    /// Puts a queued issue into the `NeedsSetup` hold state when preflight fails (e.g. a locked
    /// secret manager or missing value), preventing retry storms on subsequent GitHub syncs while
    /// retaining its queue entry and GitHub labels.
    pub fn hold_item_for_setup(&mut self, key: &WorkKey, reason: &str) -> bool {
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        item.stage = WorkQueueStage::NeedsSetup;
        item.status_text = format!("Needs setup: {reason}");
        true
    }

    /// Puts an item just moved to In progress into the `NeedsSetup` hold state when its run
    /// couldn't start, with `reason`. No run or agent goes with it, and the run number it was
    /// given is handed out again when no later one has been.
    pub fn hold_unstarted_item_for_setup(&mut self, key: &WorkKey, reason: &str) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.work_key == *key) else {
            return false;
        };
        if let Some(run_number) = item.run_number.take()
            && self.next_run_number == run_number.saturating_add(1)
        {
            self.next_run_number = run_number;
        }
        item.agent_provider = None;
        item.stage = WorkQueueStage::NeedsSetup;
        item.status_text = format!("Needs setup: {reason}");
        true
    }

    /// Puts an item just moved to In progress back in `ReadyForAgents` when its run wasn't
    /// started because its workflow is held back (BRUK-106): it waits there until the workflow
    /// can run. No run or agent goes with it, and the run number it was given is handed out again
    /// when no later one has been.
    pub fn return_unstarted_item(&mut self, key: &WorkKey) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.work_key == *key) else {
            return false;
        };
        if let Some(run_number) = item.run_number.take()
            && self.next_run_number == run_number.saturating_add(1)
        {
            self.next_run_number = run_number;
        }
        item.agent_provider = None;
        item.stage = WorkQueueStage::ReadyForAgents;
        self.refresh_ready_labels();
        true
    }

    /// Moves all `NeedsSetup` held items back to `ReadyForAgents` and returns their work keys.
    pub fn resume_setup_held_items(&mut self) -> Vec<WorkKey> {
        let mut resumed = Vec::new();
        for item in &mut self.items {
            if item.stage == WorkQueueStage::NeedsSetup {
                item.stage = WorkQueueStage::ReadyForAgents;
                item.status_text = "Queued".to_owned();
                resumed.push(item.work_key.clone());
            }
        }
        resumed
    }

    /// Starts a `ReadyForAgents` issue immediately, assigning a new run number.
    pub fn start_issue(&mut self, key: &WorkKey) -> Result<u32, WorkQueueError> {
        let idx = self
            .items
            .iter()
            .position(|item| item.work_key == *key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if self.items[idx].stage != WorkQueueStage::ReadyForAgents {
            return Err(WorkQueueError::InvalidStageTransition(
                self.items[idx].reference(),
            ));
        }
        if self.tracker_completed(&self.items[idx].work_key) {
            return Err(WorkQueueError::IssueCompleted(self.items[idx].reference()));
        }

        let run_number = self.next_run_number;
        self.next_run_number += 1;

        let item = &mut self.items[idx];
        item.stage = WorkQueueStage::InProgress;
        item.run_number = Some(run_number);
        item.agent_provider = Some("Claude".to_owned());
        item.status_text = "Claude · step 1 of 4".to_owned();

        self.refresh_ready_labels();
        Ok(run_number)
    }

    /// Starts the first issue in `ReadyForAgents`.
    pub fn start_next_queued(&mut self) -> Result<(WorkKey, u32), WorkQueueError> {
        self.start_next_queued_where(|_| true)
    }

    /// Starts the first issue in `ReadyForAgents` that `startable` lets start: one whose
    /// workflow isn't held back, say.
    pub fn start_next_queued_where(
        &mut self,
        startable: impl Fn(&WorkQueueItem) -> bool,
    ) -> Result<(WorkKey, u32), WorkQueueError> {
        let next_issue = self
            .items_in_stage(WorkQueueStage::ReadyForAgents)
            .into_iter()
            .find(|item| !self.tracker_completed(&item.work_key) && startable(item))
            .map(|item| item.work_key.clone())
            .ok_or(WorkQueueError::NoQueuedIssues)?;
        let run_number = self.start_issue(&next_issue)?;
        Ok((next_issue, run_number))
    }

    /// Overrides the workflow assigned to a queued issue.
    pub fn reassign_workflow(
        &mut self,
        key: &WorkKey,
        workflow_name: &str,
    ) -> Result<(), WorkQueueError> {
        let workflow_name = workflow_name.trim();
        if workflow_name.is_empty() {
            return Err(WorkQueueError::EmptyWorkflowName);
        }
        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        item.workflow_name = workflow_name.to_owned();
        item.matched_rule = format!("manual override → {workflow_name}");
        Ok(())
    }

    /// Removes a queued issue from `ReadyForAgents` and records it under unmatched issues.
    pub fn skip_issue(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let idx = self
            .items
            .iter()
            .position(|item| item.work_key == *key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if self.items[idx].stage != WorkQueueStage::ReadyForAgents {
            return Err(WorkQueueError::InvalidStageTransition(
                self.items[idx].reference(),
            ));
        }

        let removed = self.items.remove(idx);
        self.manually_queued_work.remove(key);
        self.skipped_work.insert(key.clone());
        let labels = self
            .issue_labels
            .get(key)
            .cloned()
            .unwrap_or_else(|| vec![removed.label.clone()]);
        self.unmatched_details.insert(
            removed.work_key.clone(),
            (removed.description.clone(), removed.issue_url.clone()),
        );
        self.unmatched_issues.insert(
            0,
            UnmatchedIssue {
                work_key: removed.work_key,
                key: removed.key,
                title: removed.title,
                labels,
                reason: "Skipped from queue".to_owned(),
            },
        );
        self.refresh_ready_labels();
        Ok(())
    }

    /// Approves a `NeedsYou` review gate and moves the issue to `DoneThisWeek`.
    pub fn approve_review(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if item.stage != WorkQueueStage::NeedsYou {
            return Err(WorkQueueError::InvalidStageTransition(item.reference()));
        }

        item.stage = WorkQueueStage::DoneThisWeek;
        item.status_text = "PR merged · issue closed".to_owned();
        Ok(())
    }

    /// Sends a `NeedsYou` item back to `InProgress` to address review feedback.
    pub fn request_changes(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if item.stage != WorkQueueStage::NeedsYou {
            return Err(WorkQueueError::InvalidStageTransition(item.reference()));
        }

        item.stage = WorkQueueStage::InProgress;
        let provider = item.agent_provider.as_deref().unwrap_or("Claude");
        item.status_text = format!("{provider} · addressing review feedback");
        Ok(())
    }

    /// Stops an `InProgress` run and moves the issue back to `ReadyForAgents`.
    pub fn stop_in_progress(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if item.stage != WorkQueueStage::InProgress {
            return Err(WorkQueueError::InvalidStageTransition(item.reference()));
        }

        item.stage = WorkQueueStage::ReadyForAgents;
        item.run_number = None;
        item.agent_provider = None;
        self.refresh_ready_labels();
        Ok(())
    }

    /// Moves an In progress item on when its workflow run ends: to Done when the run succeeded or
    /// failed (Re-queue Issue runs it again), or back to Ready for agents when it was stopped.
    /// Returns whether the item moved; an item no longer In progress is left alone.
    /// Marks the item run `run_number` is for while the run is held before a step (BRUK-105): it
    /// stays in progress, saying so (`"Run #3 frozen"`). Returns whether it marked one.
    pub fn mark_item_run_held(&mut self, key: &WorkKey, run_number: u32, state: &str) -> bool {
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        if item.stage != WorkQueueStage::InProgress || item.run_number != Some(run_number) {
            return false;
        }
        item.status_text = format!("Run #{run_number} {}", state.to_lowercase());
        true
    }

    pub fn finish_item_run(
        &mut self,
        key: &WorkKey,
        run_number: u32,
        outcome: QueueRunOutcome,
    ) -> bool {
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        if item.stage != WorkQueueStage::InProgress {
            return false;
        }
        match outcome {
            QueueRunOutcome::Succeeded => {
                item.stage = WorkQueueStage::DoneThisWeek;
                item.status_text = format!("Run #{run_number} succeeded");
            }
            QueueRunOutcome::Failed => {
                item.stage = WorkQueueStage::DoneThisWeek;
                item.status_text = format!("Run #{run_number} failed");
            }
            QueueRunOutcome::Stopped => {
                item.stage = WorkQueueStage::ReadyForAgents;
                item.status_text = "Queued".to_owned();
                item.run_number = None;
                item.agent_provider = None;
            }
        }
        self.refresh_ready_labels();
        true
    }

    /// Takes the item run `run_number` failed for back to In progress as Retry Step runs again the
    /// step the run failed at (BRUK-250): it ends as the run ends this time
    /// ([`Self::finish_item_run`]). Returns whether it took one back: an item in Done for that run,
    /// and not because the tracker completed it. One Re-queue Issue sent back since, or another
    /// run took, stays as it is.
    pub fn retry_item_run(&mut self, key: &WorkKey, run_number: u32) -> bool {
        let completed = self.tracker_completed(key);
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        if item.stage != WorkQueueStage::DoneThisWeek
            || item.run_number != Some(run_number)
            || completed
        {
            return false;
        }
        item.stage = WorkQueueStage::InProgress;
        item.status_text = format!("Run #{run_number} · retrying a step");
        self.refresh_ready_labels();
        true
    }

    /// Moves items left In progress by a run that is no longer going (Bruk quit during it) back to
    /// Ready for agents, and returns their work keys.
    pub fn requeue_interrupted_runs(
        &mut self,
        still_running: impl Fn(&WorkKey) -> bool,
    ) -> Vec<WorkKey> {
        let mut requeued = Vec::new();
        for item in &mut self.items {
            if item.stage == WorkQueueStage::InProgress && !still_running(&item.work_key) {
                item.stage = WorkQueueStage::ReadyForAgents;
                item.status_text = "Queued".to_owned();
                item.run_number = None;
                item.agent_provider = None;
                requeued.push(item.work_key.clone());
            }
        }
        if !requeued.is_empty() {
            self.refresh_ready_labels();
        }
        requeued
    }

    /// Re-queues a `DoneThisWeek` issue a Bruk run finished back into `ReadyForAgents`. One the
    /// tracker completed can't be ([`Self::can_requeue`]).
    pub fn requeue_issue(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let (stage, reference) = self
            .work_item(key)
            .map(|item| (item.stage, item.reference()))
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;
        if stage != WorkQueueStage::DoneThisWeek {
            return Err(WorkQueueError::InvalidStageTransition(reference));
        }
        if !self.can_requeue(key) {
            return Err(WorkQueueError::IssueCompleted(reference));
        }

        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;
        item.stage = WorkQueueStage::ReadyForAgents;
        item.run_number = None;
        item.agent_provider = None;
        self.refresh_ready_labels();
        Ok(())
    }

    /// Whether Re-queue Issue can send issue `key` from Done back to Ready for agents:
    /// a Bruk run finished it, and the tracker hasn't completed it since.
    pub fn can_requeue(&self, key: &WorkKey) -> bool {
        self.work_item(key).is_some_and(|item| {
            item.stage == WorkQueueStage::DoneThisWeek && !self.tracker_completed(&item.work_key)
        })
    }

    /// Whether the last sync that listed issue `key` said the tracker completed it, or
    /// the queue shows it in Done as such.
    fn tracker_completed(&self, key: &WorkKey) -> bool {
        self.snapshot(key).is_some_and(Issue::is_completed)
            || self
                .work_item(key)
                .is_some_and(WorkQueueItem::completed_in_tracker)
    }

    /// Promotes an unmatched issue into `ReadyForAgents` using current intake rules.
    pub fn queue_unmatched_issue(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let idx = self
            .unmatched_issues
            .iter()
            .position(|issue| issue.work_key == *key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        let unmatched = self.unmatched_issues.remove(idx);
        self.skipped_work.remove(key);
        self.manually_queued_work.insert(key.clone());
        let synthetic_issue = self
            .issue_snapshots
            .get(&unmatched.work_key)
            .cloned()
            .unwrap_or_else(|| {
                let issue = Issue::new(unmatched.work_key.number, unmatched.title.clone(), "")
                    .with_labels(unmatched.labels.iter().cloned());
                match &unmatched.key {
                    Some(key) => issue.with_key(key.clone()),
                    None => issue,
                }
            });
        let primary_label = self.pick_primary_badge(&synthetic_issue);
        let (workflow_name, matched_rule) = self
            .match_workflow_for_issue(&synthetic_issue)
            .unwrap_or_else(|| self.match_workflow_for_label(&primary_label));
        let (description, issue_url) = self
            .unmatched_details
            .remove(&unmatched.work_key)
            .unwrap_or_else(|| {
                (
                    format!(
                        "Manually queued from unmatched tracker issues ({}).",
                        unmatched.reason
                    ),
                    format!(
                        "https://github.com/{}/issues/{}",
                        self.repo_slug, unmatched.work_key.number
                    ),
                )
            });

        self.items.push(WorkQueueItem {
            work_key: unmatched.work_key,
            key: synthetic_issue.key.clone().or(unmatched.key),
            title: unmatched.title,
            description,
            label: primary_label,
            workflow_name,
            intake_id: None,
            matched_rule,
            stage: WorkQueueStage::ReadyForAgents,
            run_number: None,
            status_text: "Queued".to_owned(),
            agent_provider: None,
            issue_url,
            completed_at: None,
        });
        self.refresh_ready_labels();
        Ok(())
    }

    /// Simulates syncing from the issue tracker, pulling the next mocked issue if available.
    pub fn sync_issues(&mut self) -> Option<WorkQueueItem> {
        if self.sync_backlog.is_empty() {
            return None;
        }
        let mut next = self.sync_backlog.remove(0);
        let (workflow_name, matched_rule) = self.match_workflow_for_label(&next.label);
        next.workflow_name = workflow_name;
        next.matched_rule = matched_rule;
        self.items.push(next.clone());
        self.refresh_ready_labels();
        Some(next)
    }

    /// The project's issues a person can run a workflow for: those the last sync listed open, and
    /// those the queue holds that aren't done, newest first. Each has what the queue knows of it.
    /// None the tracker completed is among them, even one a run is still working on.
    pub fn known_issues(&self) -> Vec<Issue> {
        self.known_work().into_values().rev().collect()
    }

    pub fn known_work(&self) -> BTreeMap<WorkKey, Issue> {
        let mut issues: BTreeMap<WorkKey, Issue> = self
            .issue_snapshots
            .iter()
            .filter(|(key, _)| !self.tracker_completed(key))
            .map(|(key, issue)| (key.clone(), issue.clone()))
            .collect();
        for item in &self.items {
            if item.stage != WorkQueueStage::DoneThisWeek && !self.tracker_completed(&item.work_key)
            {
                issues
                    .entry(item.work_key.clone())
                    .or_insert_with(|| self.issue_from_item(item));
            }
        }
        for unmatched in &self.unmatched_issues {
            issues.entry(unmatched.work_key.clone()).or_insert_with(|| {
                let (body, url) = self
                    .unmatched_details
                    .get(&unmatched.work_key)
                    .cloned()
                    .unwrap_or_default();
                let issue = Issue::new(unmatched.work_key.number, unmatched.title.clone(), url)
                    .with_body(body)
                    .with_labels(unmatched.labels.iter().cloned());
                match &unmatched.key {
                    Some(key) => issue.with_key(key.clone()),
                    None => issue,
                }
            });
        }
        issues
    }

    /// The exact item among [`Self::known_work`].
    pub fn known_issue(&self, key: &WorkKey) -> Option<Issue> {
        self.known_work().remove(key)
    }

    pub fn work_reference(&self, key: &WorkKey) -> String {
        let display_key = self
            .work_item(key)
            .and_then(|item| item.key.as_deref())
            .or_else(|| {
                self.unmatched_issues
                    .iter()
                    .find(|issue| issue.work_key == *key)
                    .and_then(|issue| issue.key.as_deref())
            })
            .or_else(|| self.snapshot(key).and_then(|issue| issue.key.as_deref()));
        issue_reference(key.number, display_key)
    }

    /// Drop pending work even for kinds without an enabled intake. Keep run history.
    pub fn remove_source_work(&mut self, source_id: &ProjectSourceId) {
        let original_count = self.items.len();
        self.sync_backlog
            .retain(|item| &item.work_key.source_id != source_id);
        for kind in [WorkKind::Issue, WorkKind::PullRequest] {
            self.clear_waiting_work(ListingScope { source_id, kind });
        }
        if self.items.len() != original_count {
            self.refresh_ready_labels();
        }
    }

    fn clear_waiting_work(&mut self, scope: ListingScope<'_>) {
        self.items.retain(|item| {
            item.stage != WorkQueueStage::ReadyForAgents || !scope.contains(&item.work_key)
        });
        self.unmatched_issues
            .retain(|issue| !scope.contains(&issue.work_key));
        self.manually_queued_work.retain(|key| !scope.contains(key));
        self.skipped_work.retain(|key| !scope.contains(key));
        self.forget_issues_out_of_sight(scope, &[]);
    }

    /// Reconcile only pairs whose enabled intakes changed. A settings edit is
    /// not a fresh listing, so it cannot introduce work or retire run records.
    pub fn reconcile_intakes(&mut self, previous: &ProjectIntakes, current: &ProjectIntakes) {
        fn enabled(
            rows: &ProjectIntakes,
        ) -> BTreeMap<(&ProjectSourceId, WorkKind), Vec<&factory_types::ProjectIntake>> {
            let mut pairs = BTreeMap::new();
            for row in rows.iter().filter(|row| row.enabled) {
                pairs
                    .entry((&row.source_id, row.kind))
                    .or_insert_with(Vec::new)
                    .push(row);
            }
            pairs
        }
        let before = enabled(previous);
        let after = enabled(current);
        if before == after {
            return;
        }
        let original_count = self.items.len();
        for &(source_id, kind) in before.keys().filter(|pair| !after.contains_key(*pair)) {
            let scope = ListingScope { source_id, kind };
            self.clear_waiting_work(scope);
        }

        let mut kept = Vec::with_capacity(self.items.len());
        for mut item in std::mem::take(&mut self.items) {
            let key = &item.work_key;
            let pair = (&key.source_id, key.kind);
            if item.stage != WorkQueueStage::ReadyForAgents || before.get(&pair) == after.get(&pair)
            {
                kept.push(item);
                continue;
            }
            let issue = self
                .snapshot(key)
                .cloned()
                .unwrap_or_else(|| self.issue_from_item(&item));
            let route = current.route(&key.source_id, &issue);
            let (id, workflow) = match route {
                Some(IntakeRoute::Assigned {
                    intake_id,
                    workflow_name,
                }) => (intake_id, workflow_name),
                Some(IntakeRoute::Unassigned { intake_id }) => (intake_id, "Unassigned"),
                None => {
                    self.manually_queued_work.remove(key);
                    self.unmatched_details
                        .insert(key.clone(), (item.description, item.issue_url));
                    self.unmatched_issues.push(UnmatchedIssue {
                        work_key: item.work_key,
                        key: item.key,
                        title: item.title,
                        labels: issue.labels,
                        reason: "No matching intake".to_owned(),
                    });
                    continue;
                }
            };
            let winner = current.get(id).expect("route belongs to these intakes");
            item.intake_id = Some(id);
            item.workflow_name = workflow.to_owned();
            item.matched_rule = format!("{} → {workflow}", winner.name);
            kept.push(item);
        }
        self.items = kept;
        if self.items.len() != original_count {
            self.refresh_ready_labels();
        }
    }

    /// Updates intake filters, routing rules, and fallback workflow, then re-matches queued items.
    pub fn update_intake_rules(
        &mut self,
        intake_filters: Vec<IssueFilterClause>,
        rules: Vec<IntakeRule>,
        fallback_workflow: String,
    ) {
        let old_single_label =
            if self.intake_filters.len() == 1 && self.intake_filters[0].is_label() {
                Some(self.intake_filters[0].value.clone())
            } else {
                None
            };
        self.intake_filters = intake_filters
            .into_iter()
            .filter(|clause| !clause.is_empty())
            .collect();
        if let (Some(old_label), Some(new_clause)) = (old_single_label, self.intake_filters.first())
            && self.intake_filters.len() == 1
            && new_clause.is_label()
        {
            let old_reason = format!("Missing label {old_label}");
            let new_reason = format!("Missing label {}", new_clause.value);
            for issue in &mut self.unmatched_issues {
                if issue.reason == old_reason {
                    issue.reason = new_reason.clone();
                }
            }
        }
        self.fallback_workflow = fallback_workflow.trim().to_owned();
        self.intake_rules = rules
            .into_iter()
            .filter(|r| !r.effective_clauses().is_empty() && !r.workflow_name.trim().is_empty())
            .collect();
        self.rematch_ready_items();
    }

    /// Matches the issues waiting in Ready for agents to the intake filters and rules again. One
    /// that no longer passes the filters, or that no rule or fallback takes any more, goes back to
    /// Unmatched instead of waiting for a workflow the rules no longer give it. Only an issue's
    /// details from the last sync show whether it passes the filters, so one without them is
    /// only matched to the rules. An issue people queued themselves stays queued, with no
    /// workflow when nothing takes it, and so does a workflow someone chose for an issue.
    fn rematch_ready_items(&mut self) {
        let mut kept = Vec::with_capacity(self.items.len());
        let mut demoted = Vec::new();
        for mut item in std::mem::take(&mut self.items) {
            if item.stage != WorkQueueStage::ReadyForAgents
                || item.matched_rule.starts_with("manual override")
            {
                kept.push(item);
                continue;
            }
            let by_hand = self.queued_by_hand(&item);
            let synced = self.snapshot(&item.work_key);
            let filter_failure = synced
                .filter(|_| !by_hand)
                .and_then(|issue| self.first_intake_filter_failure(issue, true));
            let issue = synced
                .cloned()
                .unwrap_or_else(|| self.issue_from_item(&item));
            let matched = match filter_failure {
                Some(reason) => Err(reason),
                None => self
                    .match_workflow_for_issue(&issue)
                    .ok_or_else(|| "No matching intake rule".to_owned()),
            };
            match matched {
                Ok((workflow_name, matched_rule)) => {
                    item.workflow_name = workflow_name;
                    item.matched_rule = matched_rule;
                    kept.push(item);
                }
                Err(_) if by_hand => {
                    item.workflow_name = "Unassigned".to_owned();
                    item.matched_rule = "no workflow rule (assign in inspector)".to_owned();
                    kept.push(item);
                }
                Err(reason) => demoted.push((item, issue.labels, reason)),
            }
        }
        self.items = kept;
        for (item, labels, reason) in demoted.into_iter().rev() {
            self.unmatched_details
                .insert(item.work_key.clone(), (item.description, item.issue_url));
            self.unmatched_issues.insert(
                0,
                UnmatchedIssue {
                    work_key: item.work_key,
                    key: item.key,
                    title: item.title,
                    labels,
                    reason,
                },
            );
        }
        self.refresh_ready_labels();
    }

    /// Whether people queued `item` themselves, from Unmatched or by choosing its workflow. Syncs
    /// keep such an issue queued whatever the intake filters say.
    fn queued_by_hand(&self, item: &WorkQueueItem) -> bool {
        item.matched_rule.starts_with("manual override")
            || self.manually_queued_work.contains(&item.work_key)
    }

    /// The issue `item` stands for, from what the queue knows of it, for an item no sync has
    /// recorded the details of.
    fn issue_from_item(&self, item: &WorkQueueItem) -> Issue {
        let issue = Issue::new(
            item.work_key.number,
            item.title.clone(),
            item.issue_url.clone(),
        )
        .with_body(item.description.clone())
        .with_labels(
            self.issue_labels
                .get(&item.work_key)
                .cloned()
                .unwrap_or_else(|| vec![item.label.clone()]),
        );
        match &item.key {
            Some(key) => issue.with_key(key.clone()),
            None => issue,
        }
    }

    /// Drops the ad-hoc runs a queue saved before they went: they were no issue, and their runs
    /// stay in the project's run history. Saved queues go through this as they're loaded.
    pub fn forget_ad_hoc_runs(&mut self) {
        let before = self.items.len();
        self.items.retain(|item| !item.is_saved_ad_hoc_run());
        if self.items.len() != before {
            self.refresh_ready_labels();
        }
    }

    fn refresh_ready_labels(&mut self) {
        let mut first_seen = false;
        for item in &mut self.items {
            if item.stage == WorkQueueStage::ReadyForAgents {
                if !first_seen {
                    item.status_text = "Next in queue".to_owned();
                    first_seen = true;
                } else {
                    item.status_text = "Queued".to_owned();
                }
            }
        }
    }
}

/// What an item in Done says of an issue `tracker` completed: `Completed in It's a Plan ·
/// Dec 5`, the day being the one `completed_at` (ISO 8601) gives.
fn completed_status_text(tracker: &str, completed_at: &str) -> String {
    match short_day(completed_at) {
        Some(day) => format!("Completed in {tracker} · {day}"),
        None => format!("Completed in {tracker}"),
    }
}

/// `Dec 5` for an ISO 8601 date or timestamp (`2026-12-05T14:49:59Z`), or `None` when it
/// doesn't start with a date.
fn short_day(iso: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = iso.get(..10)?.split('-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    year.parse::<u16>().ok()?;
    let month: usize = month.parse().ok()?;
    let day: u8 = day.parse().ok().filter(|day| (1..=31).contains(day))?;
    let name = MONTHS.get(month.checked_sub(1)?)?;
    Some(format!("{name} {day}"))
}

fn capitalize_first(input: &str) -> String {
    let mut chars = input.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue whose fallback sends every issue to Fix issue, with issues 1 to `count` started.
    fn queue_with_started_issues(count: u32) -> ProjectWorkQueue {
        let mut queue = ProjectWorkQueue::empty("app");
        queue.update_intake_rules(Vec::new(), Vec::new(), "Fix issue".to_owned());
        let issues: Vec<Issue> = (1..=count).map(|n| labeled_issue(n, &[])).collect();
        queue.apply_issues("acme/app", &issues);
        for n in 1..=count {
            queue.start_issue(&sample_issue(n)).unwrap();
        }
        queue
    }

    /// The sidebar's badge and the inspector's Open on name the tracker without GitHub's
    /// trailing "Issues", and It's a Plan in full.
    #[test]
    fn the_short_tracker_label_drops_a_trailing_issues() {
        let mut queue = ProjectWorkQueue::empty("app");
        assert_eq!(queue.tracker_short_label(), "");
        queue.tracker_name = "GitHub Issues".to_owned();
        assert_eq!(queue.tracker_short_label(), "GitHub");
        queue.tracker_name = "It's a Plan".to_owned();
        assert_eq!(queue.tracker_short_label(), "It's a Plan");
    }

    #[test]
    fn finished_runs_move_their_items_out_of_in_progress() {
        let mut queue = queue_with_started_issues(3);
        let (done, failed, stopped) = (1, 2, 3);
        assert_eq!(queue.busy_slots(), 3);

        assert!(queue.finish_item_run(&sample_issue(done), 7, QueueRunOutcome::Succeeded));
        assert!(queue.finish_item_run(&sample_issue(failed), 8, QueueRunOutcome::Failed));
        assert!(queue.finish_item_run(&sample_issue(stopped), 9, QueueRunOutcome::Stopped));
        assert_eq!(queue.busy_slots(), 0);

        fn item(queue: &ProjectWorkQueue, n: u32) -> &WorkQueueItem {
            queue.items.iter().find(|i| i.work_key.number == n).unwrap()
        }
        assert_eq!(item(&queue, done).stage, WorkQueueStage::DoneThisWeek);
        assert_eq!(item(&queue, done).status_text, "Run #7 succeeded");
        assert_eq!(item(&queue, failed).stage, WorkQueueStage::DoneThisWeek);
        assert_eq!(item(&queue, failed).status_text, "Run #8 failed");
        assert_eq!(item(&queue, stopped).stage, WorkQueueStage::ReadyForAgents);
        // Only an item still In progress moves.
        assert!(!queue.finish_item_run(&sample_issue(done), 7, QueueRunOutcome::Failed));
        assert_eq!(item(&queue, done).status_text, "Run #7 succeeded");
    }

    /// Retry Step on the run an item failed with takes the item back to In progress, and it ends
    /// as the run ends this time (BRUK-250). An item another run took since, or one Re-queue Issue
    /// sent back, stays as it is.
    #[test]
    fn retrying_a_failed_runs_step_takes_its_item_back_to_in_progress() {
        let mut queue = queue_with_started_issues(2);
        let (retried, requeued) = (1, 2);
        let run = |queue: &ProjectWorkQueue, n: u32| {
            queue
                .work_item(&sample_issue(n))
                .unwrap()
                .run_number
                .unwrap()
        };
        let (retried_run, requeued_run) = (run(&queue, retried), run(&queue, requeued));
        assert!(queue.finish_item_run(
            &sample_issue(retried),
            retried_run,
            QueueRunOutcome::Failed
        ));
        assert!(queue.finish_item_run(
            &sample_issue(requeued),
            requeued_run,
            QueueRunOutcome::Failed
        ));
        assert_eq!(queue.busy_slots(), 0);

        // Only the run the item is for takes it back.
        assert!(!queue.retry_item_run(&sample_issue(retried), retried_run + 10));
        assert!(queue.retry_item_run(&sample_issue(retried), retried_run));
        let item = queue.work_item(&sample_issue(retried)).unwrap();
        assert_eq!(item.stage, WorkQueueStage::InProgress);
        assert_eq!(item.run_number, Some(retried_run));
        assert_eq!(
            item.status_text,
            format!("Run #{retried_run} · retrying a step")
        );
        assert_eq!(queue.busy_slots(), 1);
        assert!(!queue.retry_item_run(&sample_issue(retried), retried_run));
        assert!(queue.finish_item_run(
            &sample_issue(retried),
            retried_run,
            QueueRunOutcome::Succeeded
        ));
        assert_eq!(
            queue.work_item(&sample_issue(retried)).unwrap().status_text,
            format!("Run #{retried_run} succeeded")
        );

        queue.requeue_issue(&sample_issue(requeued)).unwrap();
        assert!(!queue.retry_item_run(&sample_issue(requeued), requeued_run));
        assert_eq!(
            queue.work_item(&sample_issue(requeued)).unwrap().stage,
            WorkQueueStage::ReadyForAgents
        );
    }

    /// The inspector says when a queued issue starts (BRUK-141): when Start Now is pressed while
    /// the project doesn't start matching work by itself, else when a run finishes while every
    /// slot is busy, else at the next check of its issue source, which starts what it can.
    #[test]
    fn a_queued_issue_says_when_it_starts() {
        use std::time::Duration;

        let mut queue = queue_with_started_issues(3);
        queue.max_agent_slots = 3;
        let in_three = NextIssueCheck::In(Duration::from_secs(150));
        assert_eq!(
            queue.starts_label(false, in_three),
            "When you press Start Now"
        );
        assert_eq!(queue.starts_label(true, in_three), "When a run finishes");

        assert!(queue.finish_item_run(&sample_issue(1), 7, QueueRunOutcome::Succeeded));
        assert_eq!(
            queue.starts_label(true, in_three),
            "At the next check (in 3 min)"
        );
        assert_eq!(
            queue.starts_label(true, NextIssueCheck::In(Duration::from_secs(5 * 60))),
            "At the next check (in 5 min)"
        );
        assert_eq!(
            queue.starts_label(true, NextIssueCheck::In(Duration::ZERO)),
            "At the next check (in 1 min)"
        );
        assert_eq!(
            queue.starts_label(true, NextIssueCheck::Running),
            "At the next check (checking now)"
        );
        // A project Bruk doesn't check by itself starts it when Start Now is pressed.
        assert_eq!(
            queue.starts_label(true, NextIssueCheck::NotScheduled),
            "When you press Start Now"
        );
        assert_eq!(
            queue.starts_label(false, NextIssueCheck::Running),
            "When you press Start Now"
        );
    }

    #[test]
    fn items_whose_run_is_gone_are_requeued() {
        let mut queue = queue_with_started_issues(2);
        let (gone, live) = (1, 2);

        assert_eq!(
            queue.requeue_interrupted_runs(|n| n == &sample_issue(live)),
            vec![sample_issue(gone)]
        );
        assert_eq!(queue.busy_slots(), 1);
        assert_eq!(queue.waiting_count(), 1);
    }

    #[test]
    fn sample_api_gateway_matches_reference_mockup() {
        let queue = ProjectWorkQueue::for_project("api-gateway");

        assert_eq!(queue.tracker_name, "GitHub Issues");
        assert_eq!(queue.repo_slug, "acme/api-gateway");
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 3);
        assert_eq!(queue.stage_count(WorkQueueStage::InProgress), 2);
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsYou), 1);
        assert_eq!(queue.stage_count(WorkQueueStage::DoneThisWeek), 2);
        assert_eq!(queue.active_queue_count(), 5);
        assert_eq!(queue.unmatched_issues.len(), 9);
        assert_eq!(queue.agent_slots_summary(), "2 of 2 busy · 3 waiting");
        assert_eq!(queue.default_selected_issue(), Some(sample_issue(331)));
        assert_eq!(queue.queue_position(&sample_issue(331)), Some((1, 3)));
        assert_eq!(
            queue.starts_label(true, NextIssueCheck::NotScheduled),
            "When a run finishes"
        );
        assert_eq!(
            queue.intake_summary_sentence(),
            "Open issues labeled agent-ready become work. Bugs go to Fix issue, docs to Docs refresh, everything else to Triage new issues."
        );
    }

    #[test]
    fn start_skip_reassign_and_review_transitions_update_counts() {
        let mut queue = ProjectWorkQueue::for_project("api-gateway");

        // Reassign workflow on #331.
        queue
            .reassign_workflow(&sample_issue(331), "Triage new issues")
            .unwrap();
        let item = queue.work_item(&sample_issue(331)).unwrap();
        assert_eq!(item.workflow_name, "Triage new issues");
        assert_eq!(item.matched_rule, "manual override → Triage new issues");

        // Start #331 -> moves to InProgress as run #45, #334 becomes Next in queue.
        let run_num = queue.start_issue(&sample_issue(331)).unwrap();
        assert_eq!(run_num, 45);
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 2);
        assert_eq!(queue.stage_count(WorkQueueStage::InProgress), 3);
        assert_eq!(
            queue.work_item(&sample_issue(334)).unwrap().status_text,
            "Next in queue"
        );
        assert_eq!(queue.queue_position(&sample_issue(334)), Some((1, 2)));

        // Skip #334 -> moves to unmatched issues.
        queue.skip_issue(&sample_issue(334)).unwrap();
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 1);
        assert_eq!(queue.unmatched_issues.len(), 10);
        assert_eq!(queue.unmatched_issues[0].work_key.number, 334);

        // Approve review gate on #318 -> moves to DoneThisWeek.
        queue.approve_review(&sample_issue(318)).unwrap();
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsYou), 0);
        assert_eq!(queue.stage_count(WorkQueueStage::DoneThisWeek), 3);
        assert_eq!(
            queue.work_item(&sample_issue(318)).unwrap().status_text,
            "PR merged · issue closed"
        );
    }

    #[test]
    fn sync_and_queueing_unmatched_issues_work() {
        let mut queue = ProjectWorkQueue::for_project("api-gateway");

        let synced = queue.sync_issues().unwrap();
        assert_eq!(synced.work_key.number, 340);
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 4);

        queue.queue_unmatched_issue(&sample_issue(338)).unwrap();
        assert_eq!(queue.unmatched_issues.len(), 8);
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 5);
    }

    #[test]
    fn update_intake_rules_rematches_queued_issues() {
        let mut queue = ProjectWorkQueue::for_project("api-gateway");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("ready-for-bot")],
            vec![IntakeRule::by_label("bug", "Triage new issues")],
            "Dependency upgrade".to_owned(),
        );

        assert_eq!(queue.intake_filters.len(), 1);
        assert_eq!(queue.intake_filters[0].value, "ready-for-bot");
        assert_eq!(
            queue.work_item(&sample_issue(331)).unwrap().workflow_name,
            "Triage new issues"
        );
        assert_eq!(
            queue.work_item(&sample_issue(329)).unwrap().workflow_name,
            "Dependency upgrade"
        );
    }

    #[test]
    fn applies_live_github_issues_and_preserves_in_flight_and_skipped_items() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            vec![
                IntakeRule::by_label("bug", "Fix issue"),
                IntakeRule::by_label("docs", "Docs refresh"),
            ],
            "Triage new issues".to_owned(),
        );

        let issues = vec![
            Issue::new(
                10,
                "Crash on empty payload".to_owned(),
                "https://github.com/acme/my-app/issues/10".to_owned(),
            )
            .with_body("Panics when body is empty.".to_owned())
            .with_labels(vec!["agent-ready".to_owned(), "bug".to_owned()])
            .with_author("alice".to_owned())
            .with_author_trusted(true),
            Issue::new(
                11,
                "Clarify CLI flags".to_owned(),
                "https://github.com/acme/my-app/issues/11".to_owned(),
            )
            .with_labels(vec!["agent-ready".to_owned()])
            .with_author_trusted(true),
            Issue::new(
                12,
                "RFC: plugin system".to_owned(),
                "https://github.com/acme/my-app/issues/12".to_owned(),
            )
            .with_body("Needs design.".to_owned())
            .with_labels(vec!["rfc".to_owned()])
            .with_author_trusted(true),
        ];

        let diff = queue.apply_issues("acme/my-app", &issues);
        assert_eq!(diff.total_open, 3);
        assert_eq!(diff.newly_queued, [10, 11].map(sample_issue));
        assert_eq!(diff.ready_count, 2);
        assert_eq!(diff.unmatched_count, 1);
        assert_eq!(
            queue.work_item(&sample_issue(10)).unwrap().workflow_name,
            "Fix issue"
        );
        assert_eq!(queue.work_item(&sample_issue(10)).unwrap().label, "bug");
        assert_eq!(
            queue.work_item(&sample_issue(11)).unwrap().workflow_name,
            "Triage new issues"
        );
        assert_eq!(queue.unmatched_issues[0].work_key.number, 12);
        assert_eq!(
            queue.unmatched_issues[0].reason,
            "Missing label agent-ready"
        );

        // Start #10, skip #11, and re-sync: #10 stays InProgress and #11 stays skipped.
        queue.start_issue(&sample_issue(10)).unwrap();
        queue.skip_issue(&sample_issue(11)).unwrap();
        let diff2 = queue.apply_issues("acme/my-app", &issues);
        assert!(diff2.newly_queued.is_empty());
        assert_eq!(
            queue.work_item(&sample_issue(10)).unwrap().stage,
            WorkQueueStage::InProgress
        );
        assert!(queue.work_item(&sample_issue(11)).is_none());
        assert_eq!(queue.unmatched_issues.len(), 2);
    }

    #[test]
    fn routes_and_filters_issues_by_assignee_and_multi_clause_github_filters() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::standard(
                standard::LABEL,
                "blocked",
                true,
            )],
            vec![
                IntakeRule::with_clauses(
                    vec![
                        IssueFilterClause::standard(standard::ASSIGNEE, "@factory-bot", false),
                        IssueFilterClause::label("bug"),
                    ],
                    "Urgent Bugfix",
                ),
                IntakeRule::by_assignee("@factory-bot", "Agent Triage"),
                IntakeRule::with_clauses(
                    vec![IssueFilterClause::standard(
                        standard::MILESTONE,
                        "v2.0",
                        false,
                    )],
                    "Release Prep",
                ),
            ],
            String::new(),
        );

        let issues = vec![
            Issue::new(
                201,
                "Fix memory leak".to_owned(),
                "https://github.com/acme/my-app/issues/201".to_owned(),
            )
            .with_labels(vec!["bug".to_owned()])
            .with_assignees(vec!["factory-bot".to_owned()])
            .with_author("alice".to_owned())
            .with_author_trusted(true),
            Issue::new(
                202,
                "Investigate flaky test".to_owned(),
                "https://github.com/acme/my-app/issues/202".to_owned(),
            )
            .with_assignees(vec!["factory-bot".to_owned()])
            .with_author_trusted(true),
            Issue::new(
                203,
                "Cut v2.0 changelog".to_owned(),
                "https://github.com/acme/my-app/issues/203".to_owned(),
            )
            .with_milestone("v2.0".to_owned())
            .with_author_trusted(true),
            Issue::new(
                204,
                "Blocked migration".to_owned(),
                "https://github.com/acme/my-app/issues/204".to_owned(),
            )
            .with_labels(vec!["blocked".to_owned()])
            .with_assignees(vec!["factory-bot".to_owned()])
            .with_author_trusted(true),
        ];

        let diff = queue.apply_issues("acme/my-app", &issues);
        assert_eq!(diff.ready_count, 3);
        assert_eq!(diff.unmatched_count, 1);
        assert_eq!(
            queue.work_item(&sample_issue(201)).unwrap().workflow_name,
            "Urgent Bugfix"
        );
        assert_eq!(
            queue.work_item(&sample_issue(201)).unwrap().matched_rule,
            "assigned to @factory-bot and has label bug → Urgent Bugfix"
        );
        assert_eq!(
            queue.work_item(&sample_issue(202)).unwrap().workflow_name,
            "Agent Triage"
        );
        assert_eq!(
            queue.work_item(&sample_issue(202)).unwrap().label,
            "@factory-bot"
        );
        assert_eq!(
            queue.work_item(&sample_issue(203)).unwrap().workflow_name,
            "Release Prep"
        );
        assert_eq!(queue.unmatched_issues[0].work_key.number, 204);
        assert_eq!(
            queue.unmatched_issues[0].reason,
            "Has excluded label blocked"
        );
    }

    /// An open issue of acme/my-app labeled agent-ready, opened by `author` with `association`.
    fn ready_issue(number: u32, author: &str, association: Option<&str>) -> Issue {
        Issue::new(
            number,
            format!("Issue {number}"),
            format!("https://github.com/acme/my-app/issues/{number}"),
        )
        .with_label("agent-ready")
        .with_author(author)
        .with_author_trusted(
            association.is_some_and(|a| ["OWNER", "MEMBER", "COLLABORATOR"].contains(&a)),
        )
    }

    fn snapshot(issues: Vec<Issue>, complete: bool) -> IssueList {
        IssueList::new("acme/my-app", issues)
            .with_server_filtered(true)
            .with_complete(complete)
    }

    #[test]
    fn an_incomplete_sync_removes_nothing_from_ready_for_agents() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            Vec::new(),
            "Fix issue".to_owned(),
        );
        let first = vec![
            ready_issue(1, "alice", Some("MEMBER")),
            ready_issue(2, "alice", Some("MEMBER")),
        ];
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(first, true),
        );
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 2);

        // #2 is missing from a sync that stopped early, so it may still be open: it stays.
        let diff = queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(vec![ready_issue(1, "alice", Some("MEMBER"))], false),
        );
        assert_eq!(diff.ready_count, 2);
        assert!(queue.work_item(&sample_issue(2)).is_some());

        // A complete sync without #2 means it was closed or stopped matching.
        let diff = queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(vec![ready_issue(1, "alice", Some("MEMBER"))], true),
        );
        assert_eq!(diff.ready_count, 1);
        assert!(queue.work_item(&sample_issue(2)).is_none());
    }

    #[test]
    fn syncs_forget_issues_the_queue_no_longer_shows() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            Vec::new(),
            "Fix issue".to_owned(),
        );
        let unlabeled = |number| {
            let mut issue = ready_issue(number, "alice", Some("MEMBER"));
            issue.labels = Vec::new();
            issue
        };
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(
                vec![
                    ready_issue(1, "alice", Some("MEMBER")),
                    ready_issue(2, "alice", Some("MEMBER")),
                    unlabeled(3),
                    unlabeled(4),
                ],
                true,
            ),
        );
        queue.start_issue(&sample_issue(1)).unwrap();
        let recorded = |queue: &ProjectWorkQueue| {
            let snapshots: Vec<u32> = queue.issue_snapshots.keys().map(|key| key.number).collect();
            let labels: Vec<u32> = queue.issue_labels.keys().map(|key| key.number).collect();
            assert_eq!(snapshots, labels);
            let details: Vec<u32> = queue
                .unmatched_details
                .keys()
                .map(|key| key.number)
                .collect();
            (snapshots, details)
        };
        assert_eq!(recorded(&queue), (vec![1, 2, 3, 4], vec![3, 4]));

        // A sync that stopped early keeps what's still queued or unmatched.
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(vec![unlabeled(3)], false),
        );
        assert_eq!(recorded(&queue), (vec![1, 2, 3], vec![3]));

        // #2 and #4 were closed: only #1, still being worked on, and #3, still open, stay.
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub Issues",
            &snapshot(vec![unlabeled(3)], true),
        );
        assert!(queue.work_item(&sample_issue(2)).is_none());
        assert_eq!(recorded(&queue), (vec![1, 3], vec![3]));
    }

    /// An open issue of acme/my-app opened by a member, with `labels`.
    fn labeled_issue(number: u32, labels: &[&str]) -> Issue {
        let mut issue = ready_issue(number, "alice", Some("MEMBER"));
        issue.labels = labels.iter().map(|label| (*label).to_owned()).collect();
        issue
    }

    /// Bruk once started ad-hoc runs from the Work Queue as items of their own, numbered from
    /// [`FIRST_AD_HOC_NUMBER`] or, before that, among the issues. A queue saved then drops them
    /// as it loads, and keeps its issues, even one labeled "ad-hoc".
    #[test]
    fn ad_hoc_runs_a_queue_saved_are_dropped_as_it_loads() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        let numbered = WorkQueueItem {
            work_key: sample_issue(FIRST_AD_HOC_NUMBER),
            key: None,
            title: "Cut v2.4".to_owned(),
            description: "Ad-hoc run launched with workflow 'Release prep'.".to_owned(),
            label: "ad-hoc".to_owned(),
            workflow_name: "Release prep".to_owned(),
            intake_id: None,
            matched_rule: "ad-hoc → Release prep".to_owned(),
            stage: WorkQueueStage::ReadyForAgents,
            run_number: None,
            status_text: "Queued".to_owned(),
            agent_provider: None,
            issue_url: String::new(),
            completed_at: None,
        };
        let among_the_issues = WorkQueueItem {
            work_key: sample_issue(3),
            stage: WorkQueueStage::DoneThisWeek,
            run_number: Some(9),
            issue_url: "https://github.com/acme/my-app/issues/3".to_owned(),
            ..numbered.clone()
        };
        let issue = WorkQueueItem {
            work_key: sample_issue(5),
            title: "Issue 5".to_owned(),
            description: "Something to fix.".to_owned(),
            intake_id: None,
            matched_rule: "fallback → Fix issue".to_owned(),
            issue_url: "https://github.com/acme/my-app/issues/5".to_owned(),
            ..numbered.clone()
        };
        queue.items = vec![numbered, among_the_issues, issue.clone()];

        queue.forget_ad_hoc_runs();
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].work_key.number, issue.work_key.number);
        assert_eq!(queue.items[0].status_text, "Next in queue");
        assert_eq!(queue.items[0].reference(), "#5");

        // Loading the queue again changes nothing.
        let before = queue.clone();
        queue.forget_ad_hoc_runs();
        assert_eq!(queue, before);
    }

    /// Run… picks from the project's issues: those the last sync listed and those the queue holds
    /// that aren't done, newest first, each with its body.
    #[test]
    fn issues_are_named_by_their_source_key_wherever_they_wait() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            Vec::new(),
            "Fix issue".to_owned(),
        );
        let ready = labeled_issue(12, &["agent-ready"]).with_key("MKT-12");
        let waiting = labeled_issue(14, &[]).with_key("MKT-14");
        let plain = labeled_issue(3, &["agent-ready"]);
        queue.apply_issues("acme.MKT", &[ready, waiting, plain]);

        assert_eq!(
            queue.work_item(&sample_issue(12)).unwrap().reference(),
            "MKT-12"
        );
        assert_eq!(queue.work_item(&sample_issue(3)).unwrap().reference(), "#3");
        assert_eq!(queue.unmatched_issues[0].reference(), "MKT-14");
        assert_eq!(queue.work_reference(&sample_issue(12)), "MKT-12");
        assert_eq!(queue.work_reference(&sample_issue(14)), "MKT-14");
        assert_eq!(queue.work_reference(&sample_issue(3)), "#3");
        assert_eq!(queue.work_reference(&sample_issue(99)), "#99");
        assert_eq!(
            queue.known_issue(&sample_issue(14)).unwrap().reference(),
            "MKT-14"
        );

        // Skipped, it keeps its key in Unmatched; queued from there, in Ready for agents.
        queue.skip_issue(&sample_issue(12)).unwrap();
        let skipped = queue
            .unmatched_issues
            .iter()
            .find(|issue| issue.work_key.number == 12)
            .unwrap();
        assert_eq!(skipped.reference(), "MKT-12");
        queue.queue_unmatched_issue(&sample_issue(14)).unwrap();
        assert_eq!(
            queue.work_item(&sample_issue(14)).unwrap().reference(),
            "MKT-14"
        );

        // Started, it's named by its key when it can't start again.
        queue.start_issue(&sample_issue(14)).unwrap();
        let err = queue.start_issue(&sample_issue(14)).unwrap_err();
        assert_eq!(
            err,
            WorkQueueError::InvalidStageTransition("MKT-14".to_owned())
        );
        assert_eq!(
            err.to_string(),
            "issue MKT-14 cannot be started from its current stage"
        );
    }

    #[test]
    fn known_issues_are_the_synced_and_queued_ones_newest_first() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            Vec::new(),
            "Fix issue".to_owned(),
        );
        let mut ready = labeled_issue(1, &["agent-ready"]);
        ready.body = "Retry on 503.".to_owned();
        queue.apply_issues("acme/my-app", &[ready, labeled_issue(2, &[])]);
        assert_eq!(queue.waiting_count(), 1);
        assert_eq!(queue.unmatched_issues.len(), 1);

        let known = queue.known_issues();
        let numbers: Vec<u32> = known.iter().map(|issue| issue.number).collect();
        assert_eq!(numbers, [2, 1]);
        assert_eq!(
            queue.known_issue(&sample_issue(1)).unwrap().body,
            "Retry on 503."
        );
        assert!(queue.known_issue(&sample_issue(3)).is_none());

        // An issue the queue holds without a sync's details is still known, by what it holds.
        let sample = ProjectWorkQueue::for_project("api-gateway");
        let known = sample.known_issue(&sample_issue(331)).unwrap();
        assert_eq!(known.title, "Add request ID to error responses");
        assert!(sample.known_issues().iter().all(|issue| {
            sample
                .work_item(&sample_issue(issue.number))
                .is_none_or(|item| item.stage != WorkQueueStage::DoneThisWeek)
        }));
    }

    #[test]
    fn rule_changes_send_ready_issues_that_no_longer_qualify_back_to_unmatched() {
        let agent_ready = || vec![IssueFilterClause::label("agent-ready")];
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            agent_ready(),
            vec![IntakeRule::by_label("bug", "Fix issue")],
            String::new(),
        );
        queue.apply_issues(
            "acme/my-app",
            &[
                labeled_issue(1, &["agent-ready", "bug"]),
                labeled_issue(2, &["agent-ready", "bug", "docs"]),
                labeled_issue(3, &["agent-ready", "bug"]),
                labeled_issue(4, &["agent-ready", "bug"]),
            ],
        );
        assert_eq!(queue.waiting_count(), 4);
        queue
            .reassign_workflow(&sample_issue(3), "Release prep")
            .unwrap();
        // #4 goes back to Unmatched and people queue it from there themselves.
        queue.skip_issue(&sample_issue(4)).unwrap();
        queue.queue_unmatched_issue(&sample_issue(4)).unwrap();

        // No rule takes #1 any more and there's no fallback: it doesn't keep waiting for Fix issue.
        queue.update_intake_rules(
            agent_ready(),
            vec![IntakeRule::by_label("docs", "Docs refresh")],
            String::new(),
        );
        assert!(queue.work_item(&sample_issue(1)).is_none());
        assert_eq!(queue.unmatched_issues[0].work_key.number, 1);
        assert_eq!(queue.unmatched_issues[0].reason, "No matching intake rule");
        assert_eq!(
            queue.work_item(&sample_issue(2)).unwrap().workflow_name,
            "Docs refresh"
        );
        // A workflow someone chose and an issue someone queued stay as they are, the queued issue
        // with no workflow now that nothing takes it.
        assert_eq!(
            queue.work_item(&sample_issue(3)).unwrap().workflow_name,
            "Release prep"
        );
        assert_eq!(
            queue.work_item(&sample_issue(4)).unwrap().workflow_name,
            "Unassigned"
        );

        // #2 doesn't have the label the filters now ask for.
        queue.update_intake_rules(
            vec![IssueFilterClause::label("ready-for-bot")],
            vec![IntakeRule::by_label("docs", "Docs refresh")],
            "Fix issue".to_owned(),
        );
        assert!(queue.work_item(&sample_issue(2)).is_none());
        let unmatched = &queue.unmatched_issues[0];
        assert_eq!(
            (unmatched.work_key.number, unmatched.reason.as_str()),
            (2, "Missing label ready-for-bot")
        );
        assert_eq!(unmatched.labels, ["agent-ready", "bug", "docs"]);
        assert!(
            queue.work_item(&sample_issue(3)).is_some()
                && queue.work_item(&sample_issue(4)).is_some()
        );
        assert_eq!(
            queue.work_item(&sample_issue(4)).unwrap().workflow_name,
            "Fix issue"
        );
        assert_eq!(queue.waiting_count(), 2);
        assert_eq!(
            queue.items_in_stage(WorkQueueStage::ReadyForAgents)[0].status_text,
            "Next in queue"
        );
    }

    #[test]
    fn the_run_count_is_the_projects_last_run_number_whatever_its_name() {
        let mut queue = ProjectWorkQueue::empty("api-gateway");
        assert_eq!(queue.total_run_count(), 0);
        queue.update_intake_rules(Vec::new(), Vec::new(), "Fix issue".to_owned());
        queue.apply_issues(
            "acme/api-gateway",
            &[labeled_issue(1, &[]), labeled_issue(2, &[])],
        );
        queue.start_issue(&sample_issue(1)).unwrap();
        assert_eq!(queue.total_run_count(), 1);
        // Runs started from the Workflows view count too.
        queue.record_latest_run_number(6);
        assert_eq!(queue.total_run_count(), 6);
        assert_eq!(queue.start_issue(&sample_issue(2)).unwrap(), 7);
        assert_eq!(queue.total_run_count(), 7);
    }

    #[test]
    fn an_item_whose_run_never_started_keeps_no_run_number() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(Vec::new(), Vec::new(), "Fix issue".to_owned());
        queue.apply_issues(
            "acme/my-app",
            &[labeled_issue(1, &[]), labeled_issue(2, &[])],
        );

        assert_eq!(queue.start_issue(&sample_issue(1)).unwrap(), 1);
        assert!(queue.hold_unstarted_item_for_setup(&sample_issue(1), "no agent is added"));
        let held = queue.work_item(&sample_issue(1)).unwrap();
        assert_eq!(held.stage, WorkQueueStage::NeedsSetup);
        assert_eq!(held.status_text, "Needs setup: no agent is added");
        assert_eq!(
            (held.run_number, held.agent_provider.as_deref()),
            (None, None)
        );
        assert_eq!(queue.total_run_count(), 0);

        // A number handed out since stays handed out.
        assert_eq!(queue.start_issue(&sample_issue(2)).unwrap(), 1);
        queue.resume_setup_held_items();
        assert_eq!(queue.start_issue(&sample_issue(1)).unwrap(), 2);
        assert!(queue.hold_unstarted_item_for_setup(&sample_issue(2), "no agent is added"));
        assert_eq!(queue.total_run_count(), 2);

        // A run that started and then stopped at a secret keeps its number.
        assert!(queue.hold_item_for_setup(&sample_issue(1), "Vault is locked"));
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().run_number,
            Some(2)
        );
    }

    /// An issue whose workflow is held back (BRUK-106) is passed over for the next one that can
    /// start, and one whose run was refused goes back to wait in Ready for agents, with no run
    /// number.
    #[test]
    fn issues_of_a_held_back_workflow_wait_in_ready_for_agents() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            Vec::new(),
            vec![IntakeRule::by_label("docs", "Docs refresh")],
            "Fix issue".to_owned(),
        );
        queue.apply_issues(
            "acme/my-app",
            &[
                labeled_issue(1, &[]),
                labeled_issue(2, &["docs"]),
                labeled_issue(3, &[]),
            ],
        );

        // Fix issue is held back: #2, for Docs refresh, starts first.
        let held = |item: &WorkQueueItem| item.workflow_name == "Fix issue";
        assert_eq!(
            queue.start_next_queued_where(|item| !held(item)),
            Ok((sample_issue(2), 1))
        );
        assert_eq!(
            queue.start_next_queued_where(|item| !held(item)),
            Err(WorkQueueError::NoQueuedIssues)
        );
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().stage,
            WorkQueueStage::ReadyForAgents
        );
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().status_text,
            "Next in queue"
        );

        // A run of #1 that was refused once it had been moved leaves it as it was.
        assert_eq!(queue.start_issue(&sample_issue(1)).unwrap(), 2);
        assert!(queue.return_unstarted_item(&sample_issue(1)));
        let waiting = queue.work_item(&sample_issue(1)).unwrap();
        assert_eq!(waiting.stage, WorkQueueStage::ReadyForAgents);
        assert_eq!(waiting.status_text, "Next in queue");
        assert_eq!(
            (waiting.run_number, waiting.agent_provider.as_deref()),
            (None, None)
        );
        assert_eq!(queue.total_run_count(), 1);
        assert_eq!(queue.start_next_queued(), Ok((sample_issue(1), 2)));
    }

    #[test]
    fn issues_from_untrusted_authors_wait_in_unmatched_unless_the_project_allows_anyone() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        assert!(queue.trusted_authors_only, "on by default");
        // As GitHub Issues' descriptor names them.
        queue.trusted_authors = "members and collaborators".to_owned();
        queue.update_intake_rules(Vec::new(), Vec::new(), "Fix issue".to_owned());
        let mut anonymous = ready_issue(6, "", None);
        anonymous.author = None;
        let issues = vec![
            ready_issue(1, "owner", Some("OWNER")),
            ready_issue(2, "collab", Some("COLLABORATOR")),
            ready_issue(3, "drive-by", Some("CONTRIBUTOR")),
            ready_issue(4, "stranger", Some("NONE")),
            ready_issue(5, "unknown", None),
            anonymous,
        ];

        let diff = queue.apply_issues("acme/my-app", &issues);
        assert_eq!(diff.newly_queued, [1, 2].map(sample_issue));
        let unmatched: Vec<(u32, &str)> = queue
            .unmatched_issues
            .iter()
            .map(|issue| (issue.work_key.number, issue.reason.as_str()))
            .collect();
        assert_eq!(
            unmatched,
            [
                (
                    3,
                    "Opened by @drive-by, not one of the project's members and collaborators"
                ),
                (
                    4,
                    "Opened by @stranger, not one of the project's members and collaborators"
                ),
                (
                    5,
                    "Opened by @unknown, not one of the project's members and collaborators"
                ),
                (
                    6,
                    "Opened by someone not among the project's members and collaborators"
                ),
            ]
        );

        // People can still queue one themselves, and it stays queued through later syncs.
        queue.queue_unmatched_issue(&sample_issue(4)).unwrap();
        queue.apply_issues("acme/my-app", &issues);
        assert_eq!(
            queue.work_item(&sample_issue(4)).map(|item| item.stage),
            Some(WorkQueueStage::ReadyForAgents)
        );

        // A queued issue whose author turns out not to be trusted goes back to Unmatched.
        let mut demoted = issues.clone();
        demoted[1].author_trusted = false;
        queue.apply_issues("acme/my-app", &demoted);
        assert!(queue.work_item(&sample_issue(2)).is_none());
        assert!(
            queue
                .unmatched_issues
                .iter()
                .any(|i| i.work_key.number == 2)
        );

        // With the check off, everyone's issues are queued.
        queue.trusted_authors_only = false;
        let diff = queue.apply_issues("acme/my-app", &demoted);
        assert_eq!(diff.newly_queued, [2, 3, 5, 6].map(sample_issue));
        assert!(queue.unmatched_issues.is_empty());
    }

    #[test]
    fn untrusted_authors_are_named_in_the_sources_words() {
        let mut queue = ProjectWorkQueue::empty("plan");
        queue.update_intake_rules(Vec::new(), Vec::new(), "Fix issue".to_owned());
        let mut anonymous = ready_issue(2, "", None);
        anonymous.author = None;
        let issues = vec![ready_issue(1, "mallory", None), anonymous];
        let reasons = |queue: &ProjectWorkQueue| -> Vec<String> {
            queue
                .unmatched_issues
                .iter()
                .map(|issue| issue.reason.clone())
                .collect()
        };

        // Until the project's settings name the source's words, Bruk's own.
        assert_eq!(queue.trusted_authors_phrase(), "trusted authors");
        queue.apply_issues("acme.MKT", &issues);
        assert_eq!(
            reasons(&queue),
            [
                "Opened by @mallory, not one of the project's trusted authors",
                "Opened by someone not among the project's trusted authors",
            ]
        );

        queue.trusted_authors = "board members".to_owned();
        queue.apply_issues("acme.MKT", &issues);
        assert_eq!(
            reasons(&queue),
            [
                "Opened by @mallory, not one of the project's board members",
                "Opened by someone not among the project's board members",
            ]
        );

        // The words come from the source each time settings are applied, never from what's saved.
        let loaded: ProjectWorkQueue =
            serde_json::from_value(serde_json::to_value(&queue).unwrap()).unwrap();
        assert_eq!(loaded.trusted_authors, "");
        assert_eq!(loaded.trusted_authors_phrase(), "trusted authors");
    }

    /// `issue`, completed in the tracker on 5 December.
    fn completed(issue: Issue) -> Issue {
        issue.with_completed_at("2026-12-05T14:49:59Z")
    }

    /// A queue that takes issues labeled agent-ready and sends bugs to Fix issue, with no
    /// fallback, so any other issue waits in Unmatched.
    fn completing_queue() -> ProjectWorkQueue {
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.update_intake_rules(
            vec![IssueFilterClause::label("agent-ready")],
            vec![IntakeRule::by_label("bug", "Fix issue")],
            String::new(),
        );
        queue
    }

    #[test]
    fn skips_manual_entries_and_labels_survive_reload_by_work_key() {
        let mut queue = completing_queue();
        let repo = ProjectSourceId::new("team:repo");
        let skipped = WorkKey::new(repo.clone(), WorkKind::Issue, 12);
        let manual = WorkKey::new(repo, WorkKind::PullRequest, 12);
        let other = WorkKey::new(ProjectSourceId::new("marketing"), WorkKind::Issue, 12);
        let sync = |queue: &mut ProjectWorkQueue, key: &WorkKey, labels: &[&str]| {
            queue.apply_issue_list(
                &key.source_id,
                key.kind,
                "Tracker",
                &snapshot(
                    vec![
                        labeled_issue(key.number, labels)
                            .with_body("Manually queued by text alone"),
                    ],
                    true,
                ),
            );
        };
        sync(&mut queue, &skipped, &["agent-ready", "bug", "ui"]);
        sync(&mut queue, &manual, &["review"]);
        sync(&mut queue, &other, &["agent-ready", "bug", "docs"]);
        queue.skip_issue(&skipped).unwrap();
        assert_eq!(
            queue.unmatched_issues[0].labels,
            ["agent-ready", "bug", "ui"]
        );
        queue.queue_unmatched_issue(&manual).unwrap();
        let saved = serde_json::to_string(&queue).unwrap();
        let mut queue: ProjectWorkQueue = serde_json::from_str(&saved).unwrap();
        assert_eq!(queue.issue_labels[&other], ["agent-ready", "bug", "docs"]);
        assert_eq!(queue.issue_labels[&manual], ["review"]);
        assert_eq!(queue.issue_labels[&skipped], ["agent-ready", "bug", "ui"]);
        sync(&mut queue, &skipped, &["agent-ready", "bug"]);
        sync(&mut queue, &manual, &["review"]);
        sync(&mut queue, &other, &["docs"]);
        assert_eq!(queue.items.len(), 1);
        assert_eq!(queue.items[0].work_key, manual);
        assert_eq!(queue.skipped_work, BTreeSet::from([skipped]));
        assert_eq!(queue.manually_queued_work, BTreeSet::from([manual]));
    }

    #[test]
    fn snapshots_and_items_survive_same_number_syncs_and_reload() {
        let mut queue = completing_queue();
        let repo = ProjectSourceId::new("team:repo");
        let plan = ProjectSourceId::new("marketing");
        let keys = [
            WorkKey::new(repo.clone(), WorkKind::Issue, 12),
            WorkKey::new(repo.clone(), WorkKind::PullRequest, 12),
            WorkKey::new(plan, WorkKind::Issue, 12),
        ];
        let sync = |queue: &mut ProjectWorkQueue, key: &WorkKey, title: &str| {
            let mut issue = bug(key.number);
            issue.title = title.to_owned();
            if key.source_id != repo {
                issue = issue.with_key("MKT-12");
            }
            queue.apply_issue_list(
                &key.source_id,
                key.kind,
                "Tracker",
                &snapshot(vec![issue], true),
            )
        };
        for (key, title) in keys.iter().zip(["Bug", "Patch", "Request"]) {
            assert_eq!(
                sync(&mut queue, key, title).newly_queued,
                std::slice::from_ref(key)
            );
        }
        let saved = serde_json::to_string(&queue).unwrap();
        let mut queue: ProjectWorkQueue = serde_json::from_str(&saved).unwrap();
        assert!(
            sync(&mut queue, &keys[1], "Revised patch")
                .newly_queued
                .is_empty()
        );
        assert_eq!(queue.items.len(), 3);
        assert_eq!(queue.known_work().len(), 3);
        for (key, title) in keys.iter().zip(["Bug", "Revised patch", "Request"]) {
            assert_eq!(queue.work_item(key).unwrap().title, title);
            assert_eq!(queue.snapshot(key).unwrap().title, title);
        }
        assert_eq!(queue.work_reference(&keys[0]), "#12");
        assert_eq!(queue.work_reference(&keys[2]), "MKT-12");
    }

    fn plan_issue(number: u32) -> WorkKey {
        WorkKey::new(ProjectSourceId::new("itsaplan"), WorkKind::Issue, number)
    }

    fn sync_from_plan(
        queue: &mut ProjectWorkQueue,
        issues: Vec<Issue>,
        complete: bool,
    ) -> IntakeDiff {
        queue.apply_issue_list(
            &ProjectSourceId::new("itsaplan"),
            WorkKind::Issue,
            "It's a Plan",
            &snapshot(issues, complete),
        )
    }

    fn bug(number: u32) -> Issue {
        labeled_issue(number, &["agent-ready", "bug"])
    }

    fn done_numbers(queue: &ProjectWorkQueue) -> Vec<u32> {
        queue
            .items_in_stage(WorkQueueStage::DoneThisWeek)
            .iter()
            .map(|item| item.work_key.number)
            .collect()
    }

    /// A completed issue the source returns shows in Done, as completed in the tracker and when.
    /// It's never queued, held in Unmatched or routed, even when no rule would take it, and it
    /// can't be started or re-queued.
    #[test]
    fn completed_issues_go_to_done_and_never_become_work() {
        let mut queue = completing_queue();
        let diff = sync_from_plan(
            &mut queue,
            vec![
                bug(1),
                completed(bug(2)),
                completed(labeled_issue(3, &["agent-ready"])),
            ],
            true,
        );
        assert_eq!(diff.total_open, 1);
        assert_eq!(
            diff.newly_queued,
            [WorkKey::new(
                ProjectSourceId::new("itsaplan"),
                WorkKind::Issue,
                1
            )]
        );
        assert_eq!(diff.ready_count, 1);
        assert_eq!(diff.unmatched_count, 0);
        assert!(queue.unmatched_issues.is_empty());
        assert_eq!(done_numbers(&queue), [2, 3]);

        let done = queue.work_item(&plan_issue(2)).unwrap();
        assert!(done.completed_in_tracker());
        assert_eq!(done.completed_at.as_deref(), Some("2026-12-05T14:49:59Z"));
        assert_eq!(done.status_text, "Completed in It's a Plan · Dec 5");
        assert_eq!(done.title, "Issue 2");
        assert_eq!(done.issue_url, "https://github.com/acme/my-app/issues/2");
        assert_eq!(done.workflow_name, "");
        assert_eq!(done.matched_rule, "");
        assert_eq!(done.run_number, None);
        assert_eq!(queue.work_item(&plan_issue(3)).unwrap().workflow_name, "");

        assert_eq!(
            queue.start_issue(&plan_issue(2)),
            Err(WorkQueueError::InvalidStageTransition("#2".to_owned()))
        );
        assert!(!queue.can_requeue(&plan_issue(2)));
        assert_eq!(
            queue.requeue_issue(&plan_issue(2)),
            Err(WorkQueueError::IssueCompleted("#2".to_owned()))
        );
        assert_eq!(
            queue.work_item(&plan_issue(2)).unwrap().stage,
            WorkQueueStage::DoneThisWeek
        );
        assert_eq!(queue.start_next_queued().unwrap().0, plan_issue(1));
        assert_eq!(
            queue.start_next_queued(),
            Err(WorkQueueError::NoQueuedIssues)
        );
    }

    /// Issues waiting in Ready for agents, in Unmatched, or in Needs setup (paused before step 1)
    /// that come back completed move to Done.
    #[test]
    fn waiting_issues_that_come_back_completed_move_to_done() {
        let mut queue = completing_queue();
        // #2 has no bug label, and no rule takes it.
        sync_from_plan(
            &mut queue,
            vec![bug(1), labeled_issue(2, &["agent-ready"]), bug(3)],
            true,
        );
        queue.start_issue(&plan_issue(3)).unwrap();
        assert!(queue.hold_item_for_setup(&plan_issue(3), "GITHUB_TOKEN is locked"));
        assert_eq!(queue.waiting_count(), 1);
        assert_eq!(queue.unmatched_issues.len(), 1);
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsSetup), 1);

        let diff = sync_from_plan(
            &mut queue,
            vec![
                completed(bug(1)),
                completed(labeled_issue(2, &["agent-ready"])),
                completed(bug(3)),
            ],
            true,
        );
        assert_eq!(diff.total_open, 0);
        assert_eq!(diff.ready_count, 0);
        assert_eq!(diff.unmatched_count, 0);
        assert!(queue.unmatched_issues.is_empty());
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsSetup), 0);
        assert_eq!(done_numbers(&queue), [1, 3, 2]);
        for number in 1..=3 {
            let item = queue.work_item(&plan_issue(number)).unwrap();
            assert!(item.completed_in_tracker(), "#{number}");
            assert_eq!(item.run_number, None, "#{number}");
            assert_eq!(item.agent_provider, None, "#{number}");
            assert_eq!(item.status_text, "Completed in It's a Plan · Dec 5");
        }
    }

    /// An issue a run is working on, or that waits on you, keeps its run when the tracker
    /// completes it, as one closed in GitHub does. One a Bruk run finished keeps its run record,
    /// and stays in Done once the source stops returning it.
    #[test]
    fn issues_with_a_run_keep_it_when_they_come_back_completed() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![bug(1), bug(2), bug(3)], true);
        let first_run = queue.start_issue(&plan_issue(1)).unwrap();
        queue.start_issue(&plan_issue(2)).unwrap();
        queue
            .items
            .iter_mut()
            .find(|item| item.work_key.number == 2)
            .unwrap()
            .stage = WorkQueueStage::NeedsYou;
        let finished_run = queue.start_issue(&plan_issue(3)).unwrap();
        assert!(queue.finish_item_run(&plan_issue(3), finished_run, QueueRunOutcome::Succeeded));
        let before: Vec<WorkQueueItem> = queue.items.clone();

        sync_from_plan(
            &mut queue,
            vec![completed(bug(1)), completed(bug(2)), completed(bug(3))],
            true,
        );
        assert_eq!(queue.items, before);
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().run_number,
            Some(first_run)
        );
        assert_eq!(
            queue.work_item(&plan_issue(2)).unwrap().stage,
            WorkQueueStage::NeedsYou
        );
        let finished = queue.work_item(&plan_issue(3)).unwrap();
        assert!(!finished.completed_in_tracker());
        assert_eq!(
            finished.status_text,
            format!("Run #{finished_run} succeeded")
        );

        // Nothing re-queues the finished issue, which the tracker completed.
        assert!(!queue.can_requeue(&plan_issue(3)));
        assert_eq!(
            queue.requeue_issue(&plan_issue(3)),
            Err(WorkQueueError::IssueCompleted("#3".to_owned()))
        );

        // Out of the source's window, the finished run stays in Done.
        sync_from_plan(&mut queue, Vec::new(), true);
        assert_eq!(queue.items, before);
    }

    /// An issue whose run was stopped after the tracker completed it waits in Ready for agents
    /// until the next sync moves it to Done, and nothing starts it meanwhile.
    #[test]
    fn nothing_starts_an_issue_the_tracker_completed_while_its_run_went_on() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![bug(1), bug(2)], true);
        let run = queue.start_issue(&plan_issue(1)).unwrap();
        sync_from_plan(&mut queue, vec![completed(bug(1)), bug(2)], true);
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().stage,
            WorkQueueStage::InProgress
        );

        assert!(queue.finish_item_run(&plan_issue(1), run, QueueRunOutcome::Stopped));
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().stage,
            WorkQueueStage::ReadyForAgents
        );
        assert_eq!(
            queue.start_issue(&plan_issue(1)),
            Err(WorkQueueError::IssueCompleted("#1".to_owned()))
        );
        assert_eq!(queue.start_next_queued().unwrap().0, plan_issue(2));
        assert_eq!(
            queue.start_next_queued(),
            Err(WorkQueueError::NoQueuedIssues)
        );

        sync_from_plan(&mut queue, vec![completed(bug(1))], true);
        assert!(
            queue
                .work_item(&plan_issue(1))
                .unwrap()
                .completed_in_tracker()
        );
    }

    /// Done shows only completed issues that would have been work: one that fails the intake
    /// filters, or whose author the project doesn't trust, is left out, not put in Unmatched.
    #[test]
    fn completed_issues_that_fail_the_intake_filters_are_left_out() {
        let mut queue = completing_queue();
        let issues = || {
            vec![
                completed(labeled_issue(1, &["bug"])),
                completed(ready_issue(2, "mallory", None).with_label("bug")),
                completed(bug(3)),
            ]
        };
        sync_from_plan(&mut queue, issues(), true);
        assert_eq!(done_numbers(&queue), [3]);
        assert!(queue.unmatched_issues.is_empty());

        // A project that queues anyone's issues shows the untrusted author's too.
        queue.trusted_authors_only = false;
        sync_from_plan(&mut queue, issues(), true);
        assert_eq!(done_numbers(&queue), [3, 2]);
        assert!(queue.unmatched_issues.is_empty());
    }

    /// Syncs count only open issues as open, and Run… never offers a completed one.
    #[test]
    fn completed_issues_are_neither_counted_as_open_nor_offered_to_run() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![bug(1), bug(2)], true);
        let known = |queue: &ProjectWorkQueue| -> Vec<u32> {
            queue
                .known_issues()
                .iter()
                .map(|issue| issue.number)
                .collect()
        };
        assert_eq!(known(&queue), [2, 1]);

        let diff = sync_from_plan(
            &mut queue,
            vec![bug(1), completed(bug(2)), completed(bug(3))],
            true,
        );
        assert_eq!(diff.total_open, 1);
        assert_eq!(known(&queue), [1]);
        assert!(queue.known_issue(&plan_issue(2)).is_none());
        assert!(queue.known_issue(&plan_issue(3)).is_none());

        // Nor one a run is still working on.
        queue.start_issue(&plan_issue(1)).unwrap();
        sync_from_plan(&mut queue, vec![completed(bug(1))], true);
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().stage,
            WorkQueueStage::InProgress
        );
        assert!(known(&queue).is_empty());
    }

    /// A tracker-completed issue the source stops returning (past its window) leaves Done at the
    /// next complete sync, not at one that stopped short, while an issue a Bruk run finished
    /// stays.
    #[test]
    fn issues_the_tracker_completed_leave_done_once_a_complete_sync_stops_returning_them() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![bug(1)], true);
        let run = queue.start_issue(&plan_issue(1)).unwrap();
        assert!(queue.finish_item_run(&plan_issue(1), run, QueueRunOutcome::Failed));
        sync_from_plan(
            &mut queue,
            vec![bug(1), completed(bug(2)), completed(bug(3))],
            true,
        );
        assert_eq!(done_numbers(&queue), [1, 2, 3]);

        sync_from_plan(&mut queue, vec![completed(bug(3))], false);
        assert_eq!(done_numbers(&queue), [1, 2, 3]);

        sync_from_plan(&mut queue, vec![completed(bug(3))], true);
        assert_eq!(done_numbers(&queue), [1, 3]);
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().status_text,
            format!("Run #{run} failed")
        );
    }

    /// An issue the tracker completed and then reopened leaves Done and goes through intake
    /// again, even from a list that stopped short.
    #[test]
    fn an_issue_reopened_in_the_tracker_goes_through_intake_again() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![completed(bug(1))], true);
        assert!(
            queue
                .work_item(&plan_issue(1))
                .unwrap()
                .completed_in_tracker()
        );

        let diff = sync_from_plan(&mut queue, vec![bug(1)], false);
        assert_eq!(
            diff.newly_queued,
            [WorkKey::new(
                ProjectSourceId::new("itsaplan"),
                WorkKind::Issue,
                1
            )]
        );
        let item = queue.work_item(&plan_issue(1)).unwrap();
        assert_eq!(item.stage, WorkQueueStage::ReadyForAgents);
        assert_eq!(item.completed_at, None);
        assert_eq!(item.workflow_name, "Fix issue");
        assert_eq!(queue.known_issue(&plan_issue(1)).unwrap().number, 1);
    }

    #[test]
    fn completed_items_say_where_and_on_what_day() {
        assert_eq!(
            completed_status_text("It's a Plan", "2026-01-09T23:59:59Z"),
            "Completed in It's a Plan · Jan 9"
        );
        assert_eq!(
            completed_status_text("GitHub Issues", "2026-12-31"),
            "Completed in GitHub Issues · Dec 31"
        );
        for not_a_day in [
            "yesterday",
            "2026-13-01",
            "2026-00-10",
            "2026-12-32",
            "26-12-05",
            "",
        ] {
            assert_eq!(
                completed_status_text("It's a Plan", not_a_day),
                "Completed in It's a Plan",
                "{not_a_day:?}"
            );
        }
        let mut queue = ProjectWorkQueue::empty("my-app");
        queue.trusted_authors_only = false;
        queue.apply_issues("acme/my-app", &[completed(bug(1))]);
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().status_text,
            "Completed in the tracker · Dec 5"
        );
    }
}
