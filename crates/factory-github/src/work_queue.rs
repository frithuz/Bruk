//! Per-project work queue domain model, intake rules, and mocked issue backlogs.

use std::collections::{BTreeMap, BTreeSet};

use factory_types::intake::{IntakeListing, ProviderMatches};
use factory_types::{
    GITHUB_ISSUE_SOURCE, IntakeId, IntakeRoute, ProjectIntake, ProjectIntakes, ProjectSourceId,
    WorkKey, WorkKind,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_module_api::issues::{
    DEFAULT_TRUSTED_AUTHORS, Issue, IssueFilterClause, IssueFilterQualifier, IssueList, WorkTarget,
    issue_reference, normalize_handle, standard,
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
    /// Unattended run paused before step 1 because a required secret or store needs setup.
    NeedsSetup,
    /// A run ended while the work remains open.
    WorkedOn,
    /// The tracker reports a state counted as complete by this project.
    Done,
}

impl WorkQueueStage {
    pub const ALL: &'static [Self] = &[
        Self::ReadyForAgents,
        Self::InProgress,
        Self::NeedsYou,
        Self::NeedsSetup,
        Self::WorkedOn,
        Self::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadyForAgents => "Ready for agents",
            Self::InProgress => "In progress",
            Self::NeedsYou => "Needs you",
            Self::NeedsSetup => "Needs setup",
            Self::WorkedOn => "Worked on",
            Self::Done => "Done",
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueRunOutcome {
    Succeeded,
    Failed,
    Stopped,
}

impl QueueRunOutcome {
    pub fn status(self, run_number: u32) -> String {
        let result = match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        };
        format!("Run #{run_number} {result}")
    }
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

/// Whole minutes until a check `wait` away, rounded up and at least one.
fn check_minutes(wait: std::time::Duration) -> u64 {
    wait.as_secs().div_ceil(60).max(1)
}

/// Routing for the linked run. A hand-queued run can have no intake even
/// when the work matched an intake by the time it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRouting {
    pub intake_id: Option<IntakeId>,
    /// Winner to compare against after the run, including no match.
    pub observed_intake_id: Option<IntakeId>,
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
    pub run_routing: Option<RunRouting>,
    pub matched_rule: String,
    pub stage: WorkQueueStage,
    /// Outcome of the linked run, independent of the tracker completion date and stage.
    pub run_outcome: Option<QueueRunOutcome>,
    pub run_number: Option<u32>,
    pub status_text: String,
    pub agent_provider: Option<String>,
    pub issue_url: String,
    /// Tracker completion date (ISO 8601), when supplied for a state counted as Done.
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
    /// A temporary non-match must not replay the same intake. Settings
    /// edits can also establish a new baseline without replacing the run.
    fn has_new_winner(&self, winner: IntakeId) -> bool {
        self.run_routing.is_some_and(|routing| {
            routing.observed_intake_id != Some(winner) && routing.intake_id != Some(winner)
        })
    }

    fn return_to_ready(&mut self) {
        self.stage = WorkQueueStage::ReadyForAgents;
        self.run_number = None;
        self.run_routing = None;
        self.run_outcome = None;
        self.agent_provider = None;
    }

    fn mark_done(&mut self, tracker: &str) {
        self.stage = WorkQueueStage::Done;
        if self.run_outcome.is_none() {
            self.run_number = None;
            self.run_routing = None;
            self.agent_provider = None;
        }
        self.status_text =
            completed_status_text(tracker, self.completed_at.as_deref().unwrap_or_default());
    }

    /// A project can count a tracker state as complete even without a completion date.
    pub fn completed_in_tracker(&self) -> bool {
        self.stage == WorkQueueStage::Done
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
    /// Last known open records for this source and kind, including unverified items.
    pub total_open: usize,
    pub newly_queued: Vec<WorkKey>,
    /// Per-listing decisions. Numbers are scoped to the requested source and kind.
    /// Reasons here must never contain a tracker title, author, or filter value.
    pub queued: Vec<u32>,
    pub unmatched: Vec<(u32, &'static str)>,
    pub dropped: Vec<u32>,
    pub retained: Vec<(u32, &'static str)>,
    pub ready_count: usize,
    pub unmatched_count: usize,
}

/// Counts describe only the records read when `complete` is false.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakePreview {
    pub matching: usize,
    pub eligible: usize,
    pub examples: Vec<IntakeExample>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeExample {
    pub identifier: String,
    pub title: String,
}

/// Last verified disposition, retained while a run owns the card. The tracker
/// label belongs to this source even if another source syncs before the run ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClosedWork {
    Done {
        tracker: String,
        /// The tracker date, or the first observed open-to-done transition.
        completed_ms: Option<i64>,
        repeat: Option<IntakeId>,
    },
    Excluded,
}

/// A settings edit can make the winner unknowable from the saved snapshot.
/// Persist that distinction from a verified non-match until this key returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum IntakeWinner {
    Verified(Option<IntakeId>),
    AwaitingProvider,
}

impl IntakeWinner {
    fn from_snapshot(
        rows: &ProjectIntakes,
        source: &ProjectSourceId,
        issue: &Issue,
        eligible: impl Fn(&ProjectIntake) -> bool,
    ) -> Self {
        // If accepting every unknown clause changes the winner, only a fresh
        // listing can establish the baseline under the new settings.
        let local = rows.route_with(source, issue, &eligible, |_, _| false);
        if local != rows.route_with(source, issue, eligible, |_, _| true) {
            return Self::AwaitingProvider;
        }
        Self::Verified(local.map(|route| match route {
            IntakeRoute::Assigned { intake_id, .. } | IntakeRoute::Unassigned { intake_id } => {
                intake_id
            }
        }))
    }
}

/// The pull requests the tracker has confirmed merged, by target repository and number.
/// Completion rules, queue stages and workflow outcomes are independent of this history.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeHistory {
    /// Whether the last pull request listing for each source was complete.
    sources: BTreeMap<ProjectSourceId, bool>,
    /// Tracker timestamps in Unix seconds.
    pub confirmed: BTreeMap<String, BTreeMap<u32, i64>>,
}

impl MergeHistory {
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn complete(&self) -> bool {
        !self.is_empty() && self.sources.values().all(|complete| *complete)
    }

    fn observe(&mut self, issue: &Issue, source_label: &str) -> bool {
        let Some(state) = issue.tracker_state.as_ref() else {
            return false;
        };
        if issue.pull_request.is_none() || issue.number == 0 || is_ad_hoc_number(issue.number) {
            return false;
        }
        if state.id != "merged" {
            return matches!(state.id.as_str(), "open" | "closed");
        }
        let Some(at) = merged_at(issue) else {
            return false;
        };
        // Take the repository from the PR itself when possible. A project's last
        // queue label can belong to an entirely different tracker.
        let url = issue
            .url
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/');
        let repository = url
            .rsplit_once("/pull/")
            .filter(|(_, number)| number.parse::<u32>() == Ok(issue.number))
            .and_then(|(repo, _)| crate::parse_github_repo_slug(repo))
            .or_else(|| crate::normalize_github_repo_slug(source_label).ok());
        let Some(repository) = repository else {
            return false;
        };
        self.confirmed
            .entry(repository.to_ascii_lowercase())
            .or_default()
            .entry(issue.number)
            .or_insert(at);
        true
    }
}

/// When the tracker says it merged the pull request, in Unix seconds.
fn merged_at(issue: &Issue) -> Option<i64> {
    issue
        .tracker_state
        .as_ref()
        .filter(|state| state.id == "merged")?;
    let date = issue.completed_at.as_deref()?;
    let at = chrono::DateTime::parse_from_rfc3339(date).ok()?;
    Some(at.timestamp()).filter(|at| *at > 0)
}

/// How far the checks of one source and kind's older closed work have come.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct ClosedChecks {
    /// The number looked up last. The next sync goes on below it.
    #[serde(skip_serializing_if = "Option::is_none")]
    last: Option<u32>,
    /// What a new choice of what counts as done has yet to reach, looked up on every sync.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    due: BTreeSet<u32>,
    /// Whether a sync has tried `due` since that choice was saved.
    tried: bool,
    /// How many choices were saved. A sync that began before the latest settles nothing for it.
    choice: u64,
}

/// How much older closed work a sync looks up per source and kind.
const CLOSED_LOOKUPS_PER_SYNC: usize = 20;

/// The work a queue knows from one source, for a sync to look up when the source's list leaves
/// it out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownWork {
    /// Looked up on every sync.
    always: BTreeSet<WorkKey>,
    /// Older closed work of each kind, looked up a little at a time.
    closed: BTreeMap<WorkKind, ClosedTurns>,
}

impl KnownWork {
    /// The numbers to look up on every sync.
    pub fn always(&self, source: &ProjectSourceId, kind: WorkKind) -> impl Iterator<Item = u32> {
        self.always
            .iter()
            .filter(move |key| key.kind == kind && &key.source_id == source)
            .map(|key| key.number)
    }

    pub fn closed(&self, kind: WorkKind) -> ClosedTurns {
        self.closed.get(&kind).cloned().unwrap_or_default()
    }
}

/// Every key is looked up.
impl From<&BTreeSet<WorkKey>> for KnownWork {
    fn from(keys: &BTreeSet<WorkKey>) -> Self {
        Self {
            always: keys.clone(),
            closed: BTreeMap::new(),
        }
    }
}

impl From<&KnownWork> for KnownWork {
    fn from(known: &KnownWork) -> Self {
        known.clone()
    }
}

/// One sync's turn at a source and kind's older closed work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClosedTurns {
    /// All of it, in the order it's looked up.
    numbers: Vec<u32>,
    /// Looked up without taking a turn, for a new choice of what counts as done.
    due: BTreeSet<u32>,
    /// The choice `due` is for.
    choice: u64,
    taken: usize,
    last: Option<u32>,
    /// Whether some of it has to wait for a later sync.
    waiting: bool,
    /// The lookups that failed.
    failed: BTreeSet<u32>,
}

impl ClosedTurns {
    pub fn numbers(&self) -> &[u32] {
        &self.numbers
    }

    /// Whether this sync still looks up `number`, which then counts as looked up. Ask only for
    /// work the list left out, in the order of [`Self::numbers`].
    pub fn take(&mut self, number: u32) -> bool {
        if self.due.contains(&number) {
            return true;
        }
        if self.taken == CLOSED_LOOKUPS_PER_SYNC {
            self.waiting = true;
            return false;
        }
        self.taken += 1;
        self.last = Some(number);
        true
    }

    /// Note that looking up `number` failed, whether or not it's closed.
    pub fn fail(&mut self, number: u32) {
        self.failed.insert(number);
    }
}

/// Complete work queue state for one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWorkQueue {
    pub project_name: String,
    pub tracker_name: String,
    pub repo_slug: String,
    /// Runtime view of project settings, restored when the project loads.
    #[serde(skip)]
    pub intakes: ProjectIntakes,
    pub workflows: Vec<ProjectWorkflowSummary>,
    pub items: Vec<WorkQueueItem>,
    pub unmatched_issues: Vec<UnmatchedIssue>,
    pub max_agent_slots: u32,
    pub next_run_number: u32,
    sync_backlog: Vec<WorkQueueItem>,
    #[serde(default)]
    issue_labels: BTreeMap<WorkKey, Vec<String>>,
    issue_snapshots: BTreeMap<WorkKey, Issue>,
    /// Preserve confirmations even when an intake or its discovery window changes.
    #[serde(default, skip_serializing_if = "MergeHistory::is_empty")]
    merges: MergeHistory,
    /// Winner at the latest listing, including provider-only matches
    /// that cannot be reconstructed from the issue snapshot at run start.
    intake_winners: BTreeMap<WorkKey, IntakeWinner>,
    /// Work closed or counted as done at its last successful read. Changing
    /// settings must not reclassify a snapshot until its next verification.
    closed_work: BTreeMap<WorkKey, ClosedWork>,
    /// Keys returned by the latest check of each source. Older snapshots stay
    /// visible during a sync or lookup failure, but cannot start automatically.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    verified_work: BTreeSet<WorkKey>,
    /// What the last sync's searches said of each issue, by the intake they were for: whether it
    /// passes the filters only its source can check. An intake is left out when no search
    /// answered for it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    source_matches: BTreeMap<WorkKey, BTreeMap<IntakeId, bool>>,
    /// Sources whose lookup before an automatic start failed. Nothing of theirs starts by itself
    /// until they sync again.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    paused_sources: BTreeSet<ProjectSourceId>,
    /// How far each source and kind's checks of older closed work have come. Saved with the
    /// queue, so short sessions still reach all of it and a new choice of what counts as done
    /// isn't forgotten when Bruk quits before the next sync.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    closed_checks: BTreeMap<ProjectSourceId, BTreeMap<WorkKind, ClosedChecks>>,
    #[serde(default)]
    unmatched_details: BTreeMap<WorkKey, (String, String)>,
    #[serde(default)]
    skipped_work: BTreeSet<WorkKey>,
    /// Issues people queued themselves from Unmatched. Syncs keep them queued even when they
    /// don't pass the intake filters or come from an author the project doesn't trust.
    #[serde(default)]
    manually_queued_work: BTreeSet<WorkKey>,
    /// Restored from project connections and module descriptors, never from saved queue data.
    #[serde(skip)]
    pub source_rules: BTreeMap<ProjectSourceId, QueueSourceRules>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSourceRules {
    pub trusted_authors_only: bool,
    pub trusted_authors: String,
    pub qualifiers: BTreeMap<WorkKind, Vec<IssueFilterQualifier>>,
    pub completion_states: BTreeMap<WorkKind, BTreeSet<String>>,
}

impl Default for QueueSourceRules {
    fn default() -> Self {
        Self {
            trusted_authors_only: true,
            trusted_authors: DEFAULT_TRUSTED_AUTHORS.into(),
            qualifiers: BTreeMap::new(),
            completion_states: BTreeMap::new(),
        }
    }
}

fn sample_issue(number: u32) -> WorkKey {
    WorkKey::new(
        ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
        WorkKind::Issue,
        number,
    )
}

/// Ordered issue intakes for the demo projects.
pub fn sample_intakes() -> ProjectIntakes {
    let rows = [
        ("Bugs", Some("bug"), "Fix issue"),
        ("Docs", Some("docs"), "Docs refresh"),
        ("Triage", None, "Triage new issues"),
    ]
    .map(|(name, label, workflow)| {
        let mut row = ProjectIntake::new(
            name,
            ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
        );
        if let Some(label) = label {
            row.filters.push(IssueFilterClause::label(label));
        }
        row.filters.push(IssueFilterClause::label("agent-ready"));
        row.workflow_name = Some(workflow.into());
        row
    });
    ProjectIntakes::try_from(Vec::from(rows)).expect("valid demo intakes")
}

struct Assignment {
    id: Option<IntakeId>,
    workflow: String,
    description: String,
}

impl Assignment {
    fn from_intake(row: &ProjectIntake) -> Self {
        let workflow = row.assigned_workflow().unwrap_or("Unassigned");
        Self {
            id: Some(row.id),
            workflow: workflow.into(),
            description: format!("{} → {workflow}", row.name),
        }
    }

    fn manual() -> Self {
        Self {
            id: None,
            workflow: "Unassigned".into(),
            description: "Manually queued".into(),
        }
    }

    fn apply(self, item: &mut WorkQueueItem) {
        item.intake_id = self.id;
        item.workflow_name = self.workflow;
        item.matched_rule = self.description;
    }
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
            intakes: ProjectIntakes::default(),
            workflows: Vec::new(),
            items: Vec::new(),
            unmatched_issues: Vec::new(),
            max_agent_slots: 2,
            next_run_number: 1,
            sync_backlog: Vec::new(),
            issue_labels: BTreeMap::new(),
            issue_snapshots: BTreeMap::new(),
            merges: MergeHistory::default(),
            intake_winners: BTreeMap::new(),
            closed_work: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            verified_work: BTreeSet::new(),
            source_matches: BTreeMap::new(),
            paused_sources: BTreeSet::new(),
            closed_checks: BTreeMap::new(),
            source_rules: BTreeMap::new(),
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
            tracker_name: "GitHub".to_owned(),
            repo_slug: slug.to_owned(),
            intakes: sample_intakes(),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
                    run_number: None,
                    status_text: "Next in queue".to_owned(),
                    agent_provider: None,
                    issue_url: url(331),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(334),
                    key: None,
                    title: "Handle expired sessions on refresh".to_owned(),
                    description: "Return a sign-in challenge when the refresh token expires.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "manual override → Dependency upgrade".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "fallback → Triage new issues".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_outcome: None,
                    run_number: Some(43),
                    status_text: "Claude · step 2 of 4".to_owned(),
                    agent_provider: Some("Claude".to_owned()),
                    issue_url: url(322),
                    completed_at: None,
                },
                WorkQueueItem {
                    work_key: sample_issue(318),
                    key: None,
                    title: "Retry transient 503 responses from the auth service".to_owned(),
                    description: "Use bounded backoff with jitter for idempotent requests and record retry metrics.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::NeedsYou,
                    run_outcome: None,
                    run_number: Some(41),
                    status_text: "Review gate".to_owned(),
                    agent_provider: Some("Codex".to_owned()),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::Done,
                    run_outcome: Some(QueueRunOutcome::Succeeded),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::Done,
                    run_outcome: Some(QueueRunOutcome::Succeeded),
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
            merges: MergeHistory::default(),
            intake_winners: BTreeMap::new(),
            closed_work: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            verified_work: BTreeSet::new(),
            source_matches: BTreeMap::new(),
            paused_sources: BTreeSet::new(),
            closed_checks: BTreeMap::new(),
            source_rules: BTreeMap::new(),
            sync_backlog: vec![
                WorkQueueItem {
                    work_key: sample_issue(340),
                    key: None,
                    title: "Propagate traceparent header to downstream gRPC calls".to_owned(),
                    description: "Ensure incoming W3C traceparent headers are forwarded on gRPC metadata so spans link across services.".to_owned(),
                    label: "bug".to_owned(),
                    workflow_name: "Fix issue".to_owned(),
                    intake_id: None,
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
            tracker_name: "GitHub".to_owned(),
            repo_slug: slug.to_owned(),
            intakes: sample_intakes(),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "label docs → Docs refresh".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_outcome: None,
                    run_number: Some(12),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::Done,
                    run_outcome: Some(QueueRunOutcome::Succeeded),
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
            merges: MergeHistory::default(),
            intake_winners: BTreeMap::new(),
            closed_work: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            verified_work: BTreeSet::new(),
            source_matches: BTreeMap::new(),
            paused_sources: BTreeSet::new(),
            closed_checks: BTreeMap::new(),
            source_rules: BTreeMap::new(),
        }
    }

    fn sample_mobile_app() -> Self {
        let slug = "acme/mobile-app";
        let url = |num: u32| format!("https://linear.app/acme/issue/MOB-{num}");

        Self {
            project_name: "mobile-app".to_owned(),
            tracker_name: "Linear".to_owned(),
            repo_slug: slug.to_owned(),
            intakes: sample_intakes(),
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::ReadyForAgents,
                    run_outcome: None,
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
                    run_routing: None,
                    matched_rule: "label bug → Fix issue".to_owned(),
                    stage: WorkQueueStage::InProgress,
                    run_outcome: None,
                    run_number: Some(14),
                    status_text: "Codex · step 2 of 3".to_owned(),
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
                    run_routing: None,
                    matched_rule: "fallback → Triage new issues".to_owned(),
                    stage: WorkQueueStage::Done,
                    run_outcome: Some(QueueRunOutcome::Succeeded),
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
            merges: MergeHistory::default(),
            intake_winners: BTreeMap::new(),
            closed_work: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            verified_work: BTreeSet::new(),
            source_matches: BTreeMap::new(),
            paused_sources: BTreeSet::new(),
            closed_checks: BTreeMap::new(),
            source_rules: BTreeMap::new(),
        }
    }

    fn sample_generic(project_name: &str) -> Self {
        let slug = format!("acme/{project_name}");
        let issue_url = format!("https://github.com/{slug}/issues/12");

        Self {
            project_name: project_name.to_owned(),
            tracker_name: "GitHub".to_owned(),
            repo_slug: slug,
            intakes: sample_intakes(),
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
                run_routing: None,
                matched_rule: "fallback → Triage new issues".to_owned(),
                stage: WorkQueueStage::ReadyForAgents,
                run_outcome: None,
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
            merges: MergeHistory::default(),
            intake_winners: BTreeMap::new(),
            closed_work: BTreeMap::new(),
            unmatched_details: BTreeMap::new(),
            skipped_work: BTreeSet::new(),
            manually_queued_work: BTreeSet::new(),
            verified_work: BTreeSet::new(),
            source_matches: BTreeMap::new(),
            paused_sources: BTreeSet::new(),
            closed_checks: BTreeMap::new(),
            source_rules: BTreeMap::new(),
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
    /// `Issues` (`Acme` for Acme Issues), or empty before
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
                format!("At the next check (in {} min)", check_minutes(wait))
            }
        }
    }

    /// Show the next check on a card or list row only when it can start the issue.
    /// Use the same minutes as the inspector's [`Self::starts_label`] (BRUK-910).
    pub fn next_check_timing(
        &self,
        auto_start: bool,
        next_check: NextIssueCheck,
    ) -> Option<String> {
        if !auto_start || self.busy_slots() >= self.max_agent_slots as usize {
            return None;
        }
        match next_check {
            NextIssueCheck::NotScheduled => None,
            NextIssueCheck::Running => Some("Checking now".to_owned()),
            NextIssueCheck::In(wait) => Some(format!("Next check in {} min", check_minutes(wait))),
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

    /// Older queues retained individual PR snapshots without listing coverage.
    pub fn merge_history(&self) -> MergeHistory {
        let mut history = self.merges.clone();
        for (key, issue) in &self.issue_snapshots {
            if key.kind == WorkKind::PullRequest
                && !self.merges.sources.contains_key(&key.source_id)
            {
                history.sources.insert(key.source_id.clone(), false);
                history.observe(issue, "");
            }
        }
        history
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

    /// Explain the same author exclusion as automatic intake, even after manual queueing.
    pub fn manual_start_warning(&self, key: &WorkKey) -> Option<String> {
        self.author_failure(key, self.snapshot(key)?)
    }

    fn author_failure(&self, key: &WorkKey, issue: &Issue) -> Option<String> {
        let rules = self.source_rules.get(&key.source_id);
        if !issue.author_trusted && rules.is_none_or(|rules| rules.trusted_authors_only) {
            let trusted = rules.map_or(DEFAULT_TRUSTED_AUTHORS, |rules| {
                rules.trusted_authors.as_str()
            });
            return Some(match issue.author.as_deref() {
                Some(author) => format!("Opened by @{author}, not one of the project's {trusted}"),
                None => format!("Opened by someone not among the project's {trusted}"),
            });
        }
        None
    }

    fn filter_failure(
        &self,
        key: &WorkKey,
        issue: &Issue,
        filters: &[IssueFilterClause],
        matches: &ProviderMatches,
    ) -> Option<String> {
        let qualifiers = self
            .source_rules
            .get(&key.source_id)
            .and_then(|rules| rules.qualifiers.get(&key.kind))
            .map_or(&[][..], Vec::as_slice);
        for clause in filters {
            match clause.matches(issue) {
                Some(true) => {}
                Some(false) => return Some(clause.mismatch_reason_in(qualifiers)),
                None => {
                    if !self.intakes.iter().any(|row| {
                        row.enabled
                            && row.source_id == key.source_id
                            && row.kind == key.kind
                            && matches.contains(row.id, issue.number)
                    }) {
                        return Some(clause.mismatch_reason_in(qualifiers));
                    }
                }
            }
        }
        None
    }

    fn intake_eligible(closed: Option<&ClosedWork>, row: &ProjectIntake) -> bool {
        match closed {
            Some(ClosedWork::Done { completed_ms, .. }) => row.accepts_completion(*completed_ms),
            Some(ClosedWork::Excluded) => false,
            None => true,
        }
    }

    fn assignment(
        &self,
        key: &WorkKey,
        issue: &Issue,
        matches: &ProviderMatches,
    ) -> Option<Assignment> {
        let closed = self.closed_work.get(key);
        let id = Self::winner(&self.intakes, key, issue, matches, closed)?;
        self.intakes.get(id).map(Assignment::from_intake)
    }

    fn winner(
        intakes: &ProjectIntakes,
        key: &WorkKey,
        issue: &Issue,
        matches: &ProviderMatches,
        closed: Option<&ClosedWork>,
    ) -> Option<IntakeId> {
        if key.kind != issue.work_kind() {
            return None;
        }
        let route = intakes.route_with(
            &key.source_id,
            issue,
            |row| Self::intake_eligible(closed, row),
            |id, _| matches.contains(id, issue.number),
        )?;
        Some(match route {
            IntakeRoute::Assigned { intake_id, .. } | IntakeRoute::Unassigned { intake_id } => {
                intake_id
            }
        })
    }

    fn record_winner(&mut self, key: &WorkKey, winner: Option<IntakeId>) {
        let previous = self
            .intake_winners
            .insert(key.clone(), IntakeWinner::Verified(winner));
        if previous == Some(IntakeWinner::AwaitingProvider)
            && let Some(routing) = self
                .work_item_mut(key)
                .and_then(|item| item.run_routing.as_mut())
        {
            routing.observed_intake_id = winner;
        }
    }

    /// Compare the latest verified open winner with the run's baseline, not
    /// the preceding poll. A temporary non-match must not replay the same intake.
    fn hand_off_open_work(&mut self, index: usize) -> bool {
        let item = &self.items[index];
        let key = &item.work_key;
        let Some(IntakeWinner::Verified(Some(id))) = self.intake_winners.get(key) else {
            return false;
        };
        if item.stage != WorkQueueStage::WorkedOn
            || item.run_outcome.is_none()
            || !item.has_new_winner(*id)
            || !self.verified_work.contains(key)
            || self
                .snapshot(key)
                .is_none_or(|issue| self.author_failure(key, issue).is_some())
        {
            return false;
        }
        let Some(row) = self.intakes.get(*id) else {
            return false;
        };
        self.manually_queued_work.remove(key);
        let item = &mut self.items[index];
        Assignment::from_intake(row).apply(item);
        item.return_to_ready();
        true
    }

    fn pick_primary_badge(&self, issue: &Issue, assignment: Option<&Assignment>) -> String {
        if let Some(first) = assignment
            .and_then(|a| a.id)
            .and_then(|id| self.intakes.get(id))
            .and_then(|row| row.filters.first())
        {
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
        if let Some(other) = issue.labels.first() {
            return other.clone();
        }
        if let Some(assignee) = issue.assignees.first() {
            return format!("@{assignee}");
        }
        "issue".to_owned()
    }

    /// Reserve the source for a fresh check before any other worker can
    /// finish and start work from this project. The older closed work it
    /// gives moves on only once [`Self::finish_closed_checks`] is called.
    pub fn begin_source_sync(&mut self, source: &ProjectSourceId) -> KnownWork {
        if let Some(complete) = self.merges.sources.get_mut(source) {
            *complete = false;
        }
        self.verified_work.retain(|key| &key.source_id != source);
        let (always, older_closed) = self.split_tracked(source, &self.intakes);
        let mut closed: BTreeMap<WorkKind, ClosedTurns> = BTreeMap::new();
        for (kind, checks) in self.closed_checks.get(source).into_iter().flatten() {
            let turns = closed.entry(*kind).or_default();
            turns.due.clone_from(&checks.due);
            turns.choice = checks.choice;
        }
        // Highest numbers first.
        for key in older_closed.iter().rev() {
            let turns = closed.entry(key.kind).or_default();
            if turns.due.contains(&key.number) || !self.merged_for_good(key) {
                turns.numbers.push(key.number);
            }
        }
        for (kind, checks) in self.closed_checks.get(source).into_iter().flatten() {
            if let (Some(turns), Some(last)) = (closed.get_mut(kind), checks.last) {
                let next = turns.numbers.partition_point(|number| *number >= last);
                turns.numbers.rotate_left(next);
            }
        }
        KnownWork { always, closed }
    }

    /// Whether `key` is a merged pull request already shown the way the current choice of what
    /// counts as done has it. A merge is final, so looking it up again would change nothing.
    fn merged_for_good(&self, key: &WorkKey) -> bool {
        let done = |closed: Option<&ClosedWork>| matches!(closed, Some(ClosedWork::Done { .. }));
        self.snapshot(key).is_some_and(|issue| {
            let now_ms = factory_types::current_unix_millis();
            let now = self.disposition(key, issue, &self.tracker_name, now_ms);
            merged_at(issue).is_some() && done(self.closed_work.get(key)) == done(now.as_ref())
        })
    }

    /// Note what a sync whose list succeeded looked up, so the next one goes on from there. Call
    /// it once the list is applied: while closed pull requests wait their turn, one of them may
    /// have been reopened and merged unseen, so the source's merge history isn't complete.
    pub fn finish_closed_checks(
        &mut self,
        source: &ProjectSourceId,
        kind: WorkKind,
        turns: &ClosedTurns,
    ) {
        if kind == WorkKind::PullRequest
            && turns.waiting
            && let Some(complete) = self.merges.sources.get_mut(source)
        {
            *complete = false;
        }
        let checks = self.closed_checks_mut(source, kind);
        checks.last = turns.last.or(checks.last);
        // A choice saved while this sync ran still gets a check of everything.
        if turns.choice != checks.choice {
            return;
        }
        // An item deleted from the tracker never answers. Once trying again gets no answer at
        // all, what's left waits its turn like the rest.
        let give_up = checks.tried && turns.due.is_subset(&turns.failed);
        checks
            .due
            .retain(|number| !give_up && turns.failed.contains(number));
        checks.tried = !checks.due.is_empty();
    }

    /// Look up all the source's closed work of this kind on its next sync, so a new choice of
    /// what counts as done reaches older items straight away. Later syncs try again what that
    /// one couldn't look up, for as long as any of it is answered.
    pub fn check_all_closed_work(&mut self, source: &ProjectSourceId, kind: WorkKind) {
        let due = self
            .tracked_keys(source)
            .into_iter()
            .filter(|key| key.kind == kind)
            .map(|key| key.number)
            .collect();
        let checks = self.closed_checks_mut(source, kind);
        checks.due = due;
        checks.tried = false;
        checks.choice += 1;
    }

    fn closed_checks_mut(&mut self, source: &ProjectSourceId, kind: WorkKind) -> &mut ClosedChecks {
        self.closed_checks
            .entry(source.clone())
            .or_default()
            .entry(kind)
            .or_default()
    }

    /// The source's known work: first what needs a fresh answer each time, then the older closed
    /// work that waits its turn. Work needs a fresh answer when it isn't closed, its card is
    /// outside Done, or one of `intakes` repeats its completion, by what counted as done when it
    /// was last read or by what does now.
    fn split_tracked(
        &self,
        source: &ProjectSourceId,
        intakes: &ProjectIntakes,
    ) -> (BTreeSet<WorkKey>, BTreeSet<WorkKey>) {
        let outside_done: BTreeSet<_> = self
            .items
            .iter()
            .filter(|item| item.stage != WorkQueueStage::Done)
            .map(|item| &item.work_key)
            .collect();
        let now_ms = factory_types::current_unix_millis();
        self.tracked_keys(source).into_iter().partition(|key| {
            let open_or_repeated = |closed: Option<&ClosedWork>| {
                closed.is_none()
                    || intakes.iter().any(|row| {
                        row.source_id == key.source_id
                            && row.kind == key.kind
                            && Self::intake_eligible(closed, row)
                    })
            };
            outside_done.contains(key)
                || open_or_repeated(self.closed_work.get(key))
                || self.snapshot(key).is_some_and(|issue| {
                    let now = self.disposition(key, issue, &self.tracker_name, now_ms);
                    open_or_repeated(now.as_ref())
                })
        })
    }

    /// A completed item may start only through its verified winning intake.
    fn completed_intake(&self, key: &WorkKey) -> Option<&ProjectIntake> {
        let ClosedWork::Done {
            repeat: Some(id),
            completed_ms,
            ..
        } = self.closed_work.get(key)?
        else {
            return None;
        };
        let row = self.intakes.get(*id)?;
        (self.verified_work.contains(key)
            && row.accepts_completion(*completed_ms)
            && self.author_failure(key, self.snapshot(key)?).is_none())
        .then_some(row)
    }

    fn can_start_item(&self, item: &WorkQueueItem) -> bool {
        let key = &item.work_key;
        if self.closed_work.contains_key(key) {
            self.completed_intake(key)
                .is_some_and(|row| item.intake_id == Some(row.id))
        } else {
            !item.completed_in_tracker()
        }
    }

    /// Manual queueing can bypass the trust check and preserve an old
    /// assignment. Check the current snapshot and intake before an automatic start.
    pub fn automatic_start_allowed(&self, item: &WorkQueueItem) -> bool {
        self.automatic_start_blocker(item).is_none()
    }

    /// Safe reason codes for automatic starts, including manually queued work.
    pub fn automatic_start_blocker(&self, item: &WorkQueueItem) -> Option<&'static str> {
        let key = &item.work_key;
        if item.stage != WorkQueueStage::ReadyForAgents {
            return Some("not_ready");
        }
        if item.workflow_name == "Unassigned" {
            return Some("unassigned");
        }
        if self.paused_sources.contains(&key.source_id) {
            return Some("source_paused");
        }
        if !self.verified_work.contains(key) {
            return Some("not_verified");
        }
        let Some(row) = item.intake_id.and_then(|id| self.intakes.get(id)) else {
            return Some("no_intake");
        };
        if !row.enabled || row.source_id != key.source_id || row.kind != key.kind {
            return Some("inactive_intake");
        }
        if row.suspended {
            return Some("suspended");
        }
        let Some(issue) = self.snapshot(key) else {
            return Some("no_snapshot");
        };
        if !self.can_start_item(item) {
            return Some("closed");
        }
        if self.author_failure(key, issue).is_some() {
            return Some("author_not_trusted");
        }
        // An issue queued by hand stays in Ready whatever the intakes say of it.
        match self.intake_winners.get(key) {
            Some(IntakeWinner::Verified(winner)) if *winner != Some(row.id) => {
                Some("intake_mismatch")
            }
            _ => None,
        }
    }

    /// Nothing from `source` starts by itself until it syncs again: a lookup before a start failed.
    pub fn pause_source_until_sync(&mut self, source: &ProjectSourceId) {
        self.paused_sources.insert(source.clone());
    }

    /// The source no longer has `key`, so it waits where it is until a sync returns it.
    pub fn mark_unverified(&mut self, key: &WorkKey) {
        self.verified_work.remove(key);
    }

    /// Applies what `key`'s source says of it now, as a sync would, leaving the rest of the queue
    /// alone. Filters only the source can check keep the last sync's answer. Call it with the item
    /// back in Ready for agents. Gives why the issue can't start by itself, if it can't.
    pub fn apply_looked_up_issue(
        &mut self,
        key: &WorkKey,
        tracker_name: &str,
        issue: &Issue,
        busy: &BTreeSet<WorkKey>,
    ) -> Option<&'static str> {
        let known = self.source_matches.get(key);
        let answers = |id| known.and_then(|known| known.get(&id)).copied();
        let untrusted = self.author_failure(key, issue).is_some();
        let closed = self.disposition(
            key,
            issue,
            tracker_name,
            factory_types::current_unix_millis(),
        );
        let route = |unknown: bool| {
            self.intakes.route_with(
                &key.source_id,
                issue,
                |row| Self::intake_eligible(closed.as_ref(), row),
                |id, _| answers(id).unwrap_or(unknown),
            )
        };
        if !untrusted && route(false) != route(true) {
            // The issue changed so that an intake now depends on a search no sync has made.
            self.mark_unverified(key);
            return Some("source_filters_unknown");
        }
        let matches = known
            .into_iter()
            .flatten()
            .filter(|(_, passes)| **passes)
            .map(|(id, _)| (*id, key.number))
            .collect();
        if key.kind == WorkKind::PullRequest
            && self.merges.sources.contains_key(&key.source_id)
            && !self.merges.observe(issue, "")
        {
            self.merges.sources.insert(key.source_id.clone(), false);
        }
        // The queue goes on naming the source that synced last.
        let shown = std::mem::replace(&mut self.tracker_name, tracker_name.to_owned());
        self.apply_issues_internal(
            ListingScope {
                source_id: &key.source_id,
                kind: key.kind,
            },
            "",
            std::slice::from_ref(issue),
            &matches,
            busy,
        );
        self.tracker_name = shown;

        let Some(IntakeWinner::Verified(Some(_))) = self.intake_winners.get(key) else {
            return Some(if self.closed_work.contains_key(key) {
                "closed"
            } else if untrusted {
                "author_not_trusted"
            } else {
                "filter_mismatch"
            });
        };
        if untrusted {
            return Some("author_not_trusted");
        }
        match self.work_item(key) {
            Some(item) => self.automatic_start_blocker(item),
            None => Some("not_queued"),
        }
    }

    /// Include work outside discovery windows, even completed items that may reopen.
    pub fn tracked_keys(&self, source: &ProjectSourceId) -> BTreeSet<WorkKey> {
        self.issue_snapshots
            .keys()
            .chain(self.items.iter().map(|item| &item.work_key))
            .chain(self.unmatched_issues.iter().map(|item| &item.work_key))
            .filter(|key| &key.source_id == source && !is_ad_hoc_number(key.number))
            .cloned()
            .collect()
    }

    /// Read the draft and its possible predecessors from a settings snapshot
    /// with the unsaved intake already added or edited in place. The draft
    /// counts as turned on, even when it's saved turned off. Closed work that
    /// no intake would take counts as last seen, without a lookup.
    pub fn preview_intake(
        &self,
        id: IntakeId,
        mut fetch: impl FnMut(&[IssueFilterClause]) -> Result<IssueList, String>,
        mut lookup: impl FnMut(WorkTarget) -> Result<Option<Issue>, String>,
    ) -> Result<IntakePreview, String> {
        let mut intakes = self.intakes.clone();
        intakes
            .edit(id, |row| row.enabled = true)
            .map_err(|err| err.to_string())?;
        let draft = intakes
            .get(id)
            .ok_or_else(|| format!("Unknown intake '{id}'"))?;
        let scope = ListingScope {
            source_id: &draft.source_id,
            kind: draft.kind,
        };
        let rows: Vec<_> = intakes
            .iter()
            .take_while(|row| row.id != id)
            .filter(|row| row.enabled && row.source_id == draft.source_id && row.kind == draft.kind)
            .chain([draft])
            .cloned()
            .collect();
        let (always, older_closed) = self.split_tracked(scope.source_id, &intakes);
        let known = always
            .union(&older_closed)
            .filter(|key| scope.contains(key))
            .map(|key| key.number);
        let mut complete = true;
        let mut lookup_error = None;
        let listing = IntakeListing::read_with_known(
            &rows,
            |filters| {
                let mut page = fetch(filters)?;
                complete &= page.complete;
                page.issues.retain(|issue| issue.work_kind() == scope.kind);
                Ok(page)
            },
            known,
            |number| {
                let key = scope.key(number);
                let answer = match self.snapshot(&key) {
                    Some(issue) if older_closed.contains(&key) => Ok(Some(issue.clone())),
                    _ => lookup(WorkTarget {
                        kind: scope.kind,
                        number,
                    }),
                };
                match answer {
                    Ok(issue) => issue
                        .filter(|issue| issue.work_kind() == scope.kind && issue.number == number),
                    Err(error) => {
                        lookup_error = Some(error);
                        None
                    }
                }
            },
        )?;
        if let Some(error) = lookup_error {
            return Err(error);
        }
        let mut preview = IntakePreview {
            matching: 0,
            eligible: 0,
            examples: Vec::new(),
            complete,
        };
        let mut seen = BTreeSet::new();
        let observed_ms = factory_types::current_unix_millis();
        for issue in &listing.list.issues {
            if !seen.insert(issue.number)
                || !draft
                    .matches_filters(issue, |row, _| listing.matches.contains(row, issue.number))
            {
                continue;
            }
            preview.matching += 1;
            let key = scope.key(issue.number);
            let closed = self.disposition(&key, issue, &self.tracker_name, observed_ms);
            if self.author_failure(&key, issue).is_none()
                && Self::winner(&intakes, &key, issue, &listing.matches, closed.as_ref())
                    == Some(id)
            {
                preview.eligible += 1;
                if preview.examples.len() < 3 {
                    preview.examples.push(IntakeExample {
                        identifier: issue.reference(),
                        title: issue.title.clone(),
                    });
                }
            }
        }
        Ok(preview)
    }

    /// Apply only the records a source returned. Even complete discovery can
    /// omit known work outside its time window.
    pub fn apply_issue_list(
        &mut self,
        source_id: &ProjectSourceId,
        kind: WorkKind,
        tracker_name: &str,
        list: &IssueList,
    ) -> IntakeDiff {
        self.apply_listing(
            source_id,
            kind,
            tracker_name,
            list,
            &ProviderMatches::default(),
            &BTreeSet::new(),
        )
    }

    pub fn apply_intake_listing(
        &mut self,
        source_id: &ProjectSourceId,
        kind: WorkKind,
        tracker_name: &str,
        listing: &IntakeListing,
    ) -> IntakeDiff {
        self.apply_intake_listing_with_runs(
            source_id,
            kind,
            tracker_name,
            listing,
            &BTreeSet::new(),
        )
    }

    /// Manual runs have no queue reservation. Include their live and held
    /// work keys when deciding which completions can repeat on this sync.
    pub fn apply_intake_listing_with_runs(
        &mut self,
        source_id: &ProjectSourceId,
        kind: WorkKind,
        tracker_name: &str,
        listing: &IntakeListing,
        busy: &BTreeSet<WorkKey>,
    ) -> IntakeDiff {
        self.apply_listing(
            source_id,
            kind,
            tracker_name,
            &listing.list,
            &listing.matches,
            busy,
        )
    }

    fn apply_listing(
        &mut self,
        source_id: &ProjectSourceId,
        kind: WorkKind,
        tracker_name: &str,
        list: &IssueList,
        matches: &ProviderMatches,
        busy: &BTreeSet<WorkKey>,
    ) -> IntakeDiff {
        if !self.intakes.discovers(source_id, kind) {
            return IntakeDiff {
                total_open: 0,
                newly_queued: Vec::new(),
                queued: Vec::new(),
                unmatched: Vec::new(),
                dropped: Vec::new(),
                retained: Vec::new(),
                ready_count: 0,
                unmatched_count: 0,
            };
        }
        if kind == WorkKind::PullRequest {
            if !self.merges.sources.contains_key(source_id) {
                self.merges = self.merge_history();
            }
            let mut complete = list.complete;
            for issue in &list.issues {
                complete &= self.merges.observe(issue, &list.source_label);
            }
            self.merges.sources.insert(source_id.clone(), complete);
        }
        let tracker = tracker_name.trim();
        if !tracker.is_empty() {
            self.tracker_name = tracker.to_owned();
        }
        self.paused_sources.remove(source_id);
        let scope = ListingScope { source_id, kind };
        self.verified_work.retain(|key| !scope.contains(key));
        self.keep_source_matches(scope, &list.issues, matches);
        self.apply_issues_internal(scope, &list.source_label, &list.issues, matches, busy)
    }

    /// Remember what the searches of this sync said of `issues`. A miss only counts for an issue
    /// that passed everything Bruk can check: another may have missed for that alone.
    fn keep_source_matches(
        &mut self,
        scope: ListingScope<'_>,
        issues: &[Issue],
        matches: &ProviderMatches,
    ) {
        let rows: Vec<_> = self
            .intakes
            .iter()
            .filter(|row| {
                row.enabled && &row.source_id == scope.source_id && row.kind == scope.kind
            })
            .collect();
        for issue in issues {
            let answers: BTreeMap<_, _> = rows
                .iter()
                .filter_map(|row| {
                    let hit = matches.contains(row.id, issue.number);
                    (hit || row.needs_source(issue)).then_some((row.id, hit))
                })
                .collect();
            let key = scope.key(issue.number);
            if answers.is_empty() {
                self.source_matches.remove(&key);
            } else {
                self.source_matches.insert(key, answers);
            }
        }
    }

    /// Classify the fresh observation against prior completion history without recording it.
    fn disposition(
        &self,
        key: &WorkKey,
        issue: &Issue,
        tracker: &str,
        observed_ms: i64,
    ) -> Option<ClosedWork> {
        let selected = self
            .source_rules
            .get(&key.source_id)
            .and_then(|rules| rules.completion_states.get(&key.kind));
        let closed = issue.is_completed()
            || issue
                .tracker_state
                .as_ref()
                .is_some_and(|state| state.is_final);
        let done = selected.map_or(closed, |ids| {
            issue
                .tracker_state
                .as_ref()
                .is_some_and(|state| ids.contains(&state.id))
        });
        if !done && !closed {
            return None;
        }
        let disposition = if done {
            // First sight of an undated final state is historical. Polling
            // the same state again must never advance its completion date.
            let completed_ms = match issue.completed_at.as_deref() {
                Some(date) => chrono::DateTime::parse_from_rfc3339(date)
                    .ok()
                    .map(|at| at.timestamp_millis()),
                None => match self.closed_work.get(key) {
                    Some(ClosedWork::Done { completed_ms, .. }) => *completed_ms,
                    _ if self.intake_winners.contains_key(key) => Some(observed_ms),
                    _ => None,
                },
            };
            ClosedWork::Done {
                tracker: tracker.to_owned(),
                completed_ms,
                repeat: None,
            }
        } else {
            ClosedWork::Excluded
        };
        Some(disposition)
    }

    /// Apply returned issues, showing tracker completions in Done.
    ///
    /// Preserves active items, worked-on items without a new winner,
    /// manual workflow overrides, and explicitly skipped work while reconciling
    /// `ReadyForAgents` and `unmatched_issues` against the ordered intakes.
    pub fn apply_issues(&mut self, source_label: &str, issues: &[Issue]) -> IntakeDiff {
        let scope = ListingScope {
            source_id: &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            kind: WorkKind::Issue,
        };
        self.verified_work.retain(|key| !scope.contains(key));
        self.apply_issues_internal(
            scope,
            source_label,
            issues,
            &ProviderMatches::default(),
            &BTreeSet::new(),
        )
    }

    /// The issues given become verified. A listing clears the marks of the rest first.
    fn apply_issues_internal(
        &mut self,
        scope: ListingScope<'_>,
        source_label: &str,
        issues: &[Issue],
        matches: &ProviderMatches,
        busy: &BTreeSet<WorkKey>,
    ) -> IntakeDiff {
        self.verified_work
            .extend(issues.iter().map(|issue| scope.key(issue.number)));
        let label = source_label.trim();
        if !label.is_empty() {
            self.repo_slug = label.to_owned();
        }
        let tracker = match self.tracker_name.trim() {
            "" => "the tracker",
            name => name,
        };
        let observed_ms = factory_types::current_unix_millis();
        let mut closed_keys = Vec::new();
        let mut open = Vec::new();
        for issue in issues {
            let key = scope.key(issue.number);
            self.issue_labels.insert(key.clone(), issue.labels.clone());
            self.issue_snapshots.insert(key.clone(), issue.clone());
            let Some(disposition) = self.disposition(&key, issue, tracker, observed_ms) else {
                self.closed_work.remove(&key);
                open.push(issue);
                continue;
            };
            if disposition == ClosedWork::Excluded {
                self.intake_winners.remove(&key);
            }
            self.closed_work.insert(key.clone(), disposition);
            self.unmatched_details.remove(&key);
            self.manually_queued_work.remove(&key);
            self.skipped_work.remove(&key);
            closed_keys.push(key);
        }
        let filters = self.intakes.common_filters(scope.source_id, scope.kind);
        let mut newly_queued = Vec::new();
        let mut queued = Vec::new();
        let mut unmatched = Vec::new();
        let mut dropped = Vec::new();
        let mut retained = Vec::new();
        for key in closed_keys {
            let was_ready = self
                .work_item(&key)
                .is_some_and(|item| item.stage == WorkQueueStage::ReadyForAgents);
            let issue = &self.issue_snapshots[&key];
            let winner = self.assignment(&key, issue, matches);
            let allowed = !busy.contains(&key) && self.author_failure(&key, issue).is_none();
            if let Some(ClosedWork::Done { repeat, .. }) = self.closed_work.get_mut(&key) {
                let id = winner.as_ref().and_then(|a| a.id);
                *repeat = id.filter(|_| allowed);
                self.record_winner(&key, id);
            }
            let assignment = winner.filter(|_| allowed);
            if !self.apply_closed_work(&key) {
                self.add_completed_issue(key.clone(), &filters, matches);
            }
            // Only a successful listing can trigger a repeat. Finishing a run
            // simply returns the card to Done until the next listing.
            if let Some(assignment) = assignment
                && let Some(item) = self.work_item_mut(&key)
            {
                match item.stage {
                    WorkQueueStage::WorkedOn
                        if item.run_outcome == Some(QueueRunOutcome::Stopped)
                            && !assignment.id.is_some_and(|id| item.has_new_winner(id)) => {}
                    WorkQueueStage::Done | WorkQueueStage::WorkedOn => {
                        assignment.apply(item);
                        item.return_to_ready();
                        newly_queued.push(key.clone());
                    }
                    WorkQueueStage::ReadyForAgents
                        if !item.matched_rule.starts_with("manual override") =>
                    {
                        assignment.apply(item)
                    }
                    _ => {}
                }
            }
            if self
                .work_item(&key)
                .is_some_and(|item| item.stage == WorkQueueStage::ReadyForAgents)
            {
                queued.push(key.number);
            } else if was_ready {
                dropped.push(key.number);
            } else {
                let reason = if busy.contains(&key) {
                    "run_active"
                } else if !allowed {
                    "author_not_trusted"
                } else {
                    "closed"
                };
                retained.push((key.number, reason));
            }
        }

        let returned: BTreeSet<_> = issues.iter().map(|issue| issue.number).collect();
        let mut next_unmatched = std::mem::take(&mut self.unmatched_issues);
        next_unmatched.retain(|item| {
            !scope.contains(&item.work_key) || !returned.contains(&item.work_key.number)
        });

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
            let description = issue_description(issue);
            let failure = self.author_failure(&work_key, issue);
            let mut assignment = self.assignment(&work_key, issue, matches);
            self.record_winner(&work_key, assignment.as_ref().and_then(|a| a.id));
            let primary_badge = self.pick_primary_badge(issue, assignment.as_ref());

            // Check if this issue is already tracked in `self.items`.
            if let Some(existing_idx) = self.items.iter().position(|item| item.work_key == work_key)
            {
                let stage = self.items[existing_idx].stage;
                let is_manual = self.queued_by_hand(&self.items[existing_idx]);

                self.items[existing_idx].completed_at = None;
                self.items[existing_idx].key = issue.key.clone();
                self.items[existing_idx].title = issue.title.clone();
                if !is_manual || !issue.body.trim().is_empty() {
                    self.items[existing_idx].description = description.clone();
                }
                self.items[existing_idx].issue_url = issue.url.clone();
                self.items[existing_idx].label = primary_badge.clone();

                if stage == WorkQueueStage::WorkedOn && self.hand_off_open_work(existing_idx) {
                    queued.push(issue.number);
                    newly_queued.push(work_key);
                    continue;
                }
                if stage != WorkQueueStage::ReadyForAgents {
                    retained.push((issue.number, stage.label()));
                    continue;
                }
                if is_manual {
                    queued.push(issue.number);
                    continue;
                }
                if failure.is_none()
                    && let Some(matched) = assignment.take()
                {
                    queued.push(issue.number);
                    matched.apply(&mut self.items[existing_idx]);
                    continue;
                }
                self.items.remove(existing_idx);
            }

            // Issue is not in `self.items` yet.
            if self.skipped_work.contains(&work_key) {
                unmatched.push((issue.number, "skipped"));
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

            let (Some(assignment), None) = (assignment, &failure) else {
                self.unmatched_details
                    .insert(work_key.clone(), (description, issue.url.clone()));
                let (reason, code) = if let Some(reason) = failure {
                    (reason, "author_not_trusted")
                } else if let Some(reason) =
                    self.filter_failure(&work_key, issue, &filters, matches)
                {
                    (reason, "filter_mismatch")
                } else {
                    ("No matching intake".to_owned(), "no_matching_intake")
                };
                unmatched.push((issue.number, code));
                next_unmatched.push(UnmatchedIssue {
                    work_key,
                    key: issue.key.clone(),
                    title: issue.title.clone(),
                    labels: issue.labels.clone(),
                    reason,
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
                workflow_name: assignment.workflow,
                intake_id: assignment.id,
                run_routing: None,
                matched_rule: assignment.description,
                stage: WorkQueueStage::ReadyForAgents,
                run_outcome: None,
                run_number: None,
                status_text: "Queued".to_owned(),
                agent_provider: None,
                issue_url: issue.url.clone(),
                completed_at: None,
            });
            queued.push(issue.number);
            newly_queued.push(work_key);
        }

        self.unmatched_issues = next_unmatched;
        self.refresh_ready_labels();

        IntakeDiff {
            total_open: self
                .issue_snapshots
                .iter()
                .filter(|(key, _)| scope.contains(key) && !self.closed_work.contains_key(*key))
                .count(),
            newly_queued,
            queued,
            unmatched,
            dropped,
            retained,
            ready_count: self
                .items
                .iter()
                .filter(|item| {
                    scope.contains(&item.work_key) && item.stage == WorkQueueStage::ReadyForAgents
                })
                .count(),
            unmatched_count: self
                .unmatched_issues
                .iter()
                .filter(|item| scope.contains(&item.work_key))
                .count(),
        }
    }

    /// Returns whether a known closure was handled. A new Done card still
    /// needs intake checks before we can add it.
    fn apply_closed_work(&mut self, key: &WorkKey) -> bool {
        let Some(disposition) = self.closed_work.get(key) else {
            return false;
        };
        let Some(index) = self.items.iter().position(|item| item.work_key == *key) else {
            return matches!(disposition, ClosedWork::Excluded);
        };
        let item = &mut self.items[index];
        if matches!(
            item.stage,
            WorkQueueStage::InProgress | WorkQueueStage::NeedsYou
        ) {
            return true;
        }
        let stopped = item.run_outcome == Some(QueueRunOutcome::Stopped);
        let ClosedWork::Done {
            tracker, repeat, ..
        } = disposition
        else {
            if !stopped {
                self.items.remove(index);
            }
            return true;
        };
        let issue = &self.issue_snapshots[key];
        item.key = issue.key.clone();
        item.title = issue.title.clone();
        item.description = issue_description(issue);
        item.issue_url = issue.url.clone();
        item.completed_at = issue.completed_at.clone();
        if stopped
            || repeat.is_some()
                && matches!(
                    item.stage,
                    WorkQueueStage::ReadyForAgents | WorkQueueStage::NeedsSetup
                )
        {
            return true;
        }
        item.mark_done(tracker);
        true
    }

    fn add_completed_issue(
        &mut self,
        work_key: WorkKey,
        filters: &[IssueFilterClause],
        matches: &ProviderMatches,
    ) {
        let ClosedWork::Done { tracker, .. } = &self.closed_work[&work_key] else {
            return;
        };
        let issue = &self.issue_snapshots[&work_key];
        if self.author_failure(&work_key, issue).is_some()
            || self
                .filter_failure(&work_key, issue, filters, matches)
                .is_some()
        {
            return;
        }
        self.items.push(WorkQueueItem {
            work_key,
            key: issue.key.clone(),
            title: issue.title.clone(),
            description: issue_description(issue),
            label: self.pick_primary_badge(issue, None),
            workflow_name: String::new(),
            intake_id: None,
            run_routing: None,
            matched_rule: String::new(),
            stage: WorkQueueStage::Done,
            run_outcome: None,
            run_number: None,
            status_text: completed_status_text(
                tracker,
                issue.completed_at.as_deref().unwrap_or_default(),
            ),
            agent_provider: None,
            issue_url: issue.url.clone(),
            completed_at: issue.completed_at.clone(),
        });
    }

    /// Explicit settings changes can remove waiting work and its snapshots.
    fn forget_issues_out_of_sight(&mut self, scope: ListingScope<'_>) {
        let in_sight: BTreeSet<WorkKey> = self
            .items
            .iter()
            .chain(&self.sync_backlog)
            .map(|item| item.work_key.clone())
            .chain(
                self.unmatched_issues
                    .iter()
                    .map(|issue| issue.work_key.clone()),
            )
            .collect();
        self.verified_work
            .retain(|key| !scope.contains(key) || in_sight.contains(key));
        self.source_matches
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.issue_labels
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.closed_work
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.intake_winners
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.issue_snapshots
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
        self.unmatched_details
            .retain(|key, _| !scope.contains(key) || in_sight.contains(key));
    }

    /// Routing priority in project settings order.
    pub fn intake_summary_sentence(&self) -> String {
        let rows = self
            .intakes
            .iter()
            .filter(|row| row.enabled)
            .map(|row| {
                let workflow = row
                    .workflow_name
                    .as_deref()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or("Unassigned");
                format!("{} → {workflow}", row.name)
            })
            .collect::<Vec<_>>();
        if rows.is_empty() {
            "No enabled intakes.".into()
        } else {
            rows.join(", ")
        }
    }

    /// Puts a queued issue into the `NeedsSetup` hold state when preflight fails (e.g. a locked
    /// secret store or missing value), preventing retry storms on subsequent GitHub syncs while
    /// retaining its queue entry and GitHub labels.
    pub fn hold_item_for_setup(&mut self, key: &WorkKey, reason: &str) -> bool {
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        item.stage = WorkQueueStage::NeedsSetup;
        item.status_text = format!("Needs setup: {reason}");
        self.apply_closed_work(key);
        true
    }

    /// Puts an item just moved to In progress into the `NeedsSetup` hold state when its run
    /// couldn't start, with `reason`. No run or agent goes with it, and the run number it was
    /// given is handed out again when no later one has been.
    pub fn hold_unstarted_item_for_setup(&mut self, key: &WorkKey, reason: &str) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.work_key == *key) else {
            return false;
        };
        item.run_routing = None;
        if let Some(run_number) = item.run_number.take()
            && self.next_run_number == run_number.saturating_add(1)
        {
            self.next_run_number = run_number;
        }
        item.agent_provider = None;
        item.stage = WorkQueueStage::NeedsSetup;
        item.status_text = format!("Needs setup: {reason}");
        self.apply_closed_work(key);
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
        item.run_routing = None;
        if let Some(run_number) = item.run_number.take()
            && self.next_run_number == run_number.saturating_add(1)
        {
            self.next_run_number = run_number;
        }
        item.agent_provider = None;
        item.stage = WorkQueueStage::ReadyForAgents;
        self.apply_closed_work(key);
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
        if !self.can_start_item(&self.items[idx]) {
            return Err(WorkQueueError::IssueCompleted(self.items[idx].reference()));
        }

        let run_number = self.next_run_number;
        self.next_run_number += 1;

        let item = &mut self.items[idx];
        item.stage = WorkQueueStage::InProgress;
        item.run_routing = Some(RunRouting {
            intake_id: item.intake_id,
            observed_intake_id: match self.intake_winners.get(key) {
                Some(IntakeWinner::Verified(id)) => *id,
                _ => match self.closed_work.get(key) {
                    Some(ClosedWork::Done { repeat, .. }) => *repeat,
                    _ => None,
                },
            },
        });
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
            .next_queued_where(startable)
            .ok_or(WorkQueueError::NoQueuedIssues)?;
        let run_number = self.start_issue(&next_issue)?;
        Ok((next_issue, run_number))
    }

    /// Choose the exact item before asking for confirmation, without reserving a slot.
    pub fn next_queued_where(&self, startable: impl Fn(&WorkQueueItem) -> bool) -> Option<WorkKey> {
        self.items_in_stage(WorkQueueStage::ReadyForAgents)
            .into_iter()
            .find(|item| self.can_start_item(item) && startable(item))
            .map(|item| item.work_key.clone())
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

    /// Approval lets the run continue. Only the tracker can complete the issue.
    pub fn approve_review(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let item = self
            .work_item_mut(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        if item.stage != WorkQueueStage::NeedsYou {
            return Err(WorkQueueError::InvalidStageTransition(item.reference()));
        }

        item.stage = WorkQueueStage::InProgress;
        item.status_text = "Review approved".to_owned();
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

    /// Record a manual stop immediately, before the worker reports its end.
    pub fn stop_in_progress(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let item = self
            .work_item(key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;
        let run = item
            .run_number
            .ok_or_else(|| WorkQueueError::InvalidStageTransition(item.reference()))?;
        if !self.finish_item_run(key, run, QueueRunOutcome::Stopped) {
            return Err(WorkQueueError::InvalidStageTransition(
                self.work_reference(key),
            ));
        }
        Ok(())
    }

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
        let Some(index) = self.items.iter().position(|item| item.work_key == *key) else {
            return false;
        };
        let item = &mut self.items[index];
        if item.stage != WorkQueueStage::InProgress || item.run_number != Some(run_number) {
            return false;
        }
        item.stage = WorkQueueStage::WorkedOn;
        item.run_outcome = Some(outcome);
        item.status_text = outcome.status(run_number);
        // Stop supersedes any handoff already observed during the run.
        if outcome == QueueRunOutcome::Stopped
            && let Some(routing) = &mut item.run_routing
            && let Some(IntakeWinner::Verified(id)) = self.intake_winners.get(key)
        {
            routing.observed_intake_id = *id;
        }
        if !self.apply_closed_work(key)
            && outcome != QueueRunOutcome::Stopped
            && self.hand_off_open_work(index)
        {
            self.refresh_ready_labels();
        }
        true
    }

    /// Retry Step takes back only the matching failed run while its work is still open.
    pub fn retry_item_run(&mut self, key: &WorkKey, run_number: u32) -> bool {
        let completed = self.tracker_completed(key);
        let Some(item) = self.work_item_mut(key) else {
            return false;
        };
        if item.stage != WorkQueueStage::WorkedOn
            || item.run_outcome != Some(QueueRunOutcome::Failed)
            || item.run_number != Some(run_number)
            || completed
        {
            return false;
        }
        item.stage = WorkQueueStage::InProgress;
        item.run_outcome = None;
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
                item.run_routing = None;
                item.agent_provider = None;
                requeued.push(item.work_key.clone());
            }
        }
        if !requeued.is_empty() {
            requeued.retain(|key| !self.apply_closed_work(key));
            self.refresh_ready_labels();
        }
        requeued
    }

    fn requeue_target(
        &self,
        key: &WorkKey,
    ) -> Result<(usize, Option<&ProjectIntake>), WorkQueueError> {
        let index = self
            .items
            .iter()
            .position(|item| item.work_key == *key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;
        let item = &self.items[index];
        let assignment = if self.tracker_completed(key) {
            let Some(row) = self
                .completed_intake(key)
                .filter(|_| item.run_outcome == Some(QueueRunOutcome::Stopped))
            else {
                return Err(WorkQueueError::IssueCompleted(item.reference()));
            };
            Some(row)
        } else {
            None
        };
        if item.stage != WorkQueueStage::WorkedOn {
            return Err(WorkQueueError::InvalidStageTransition(item.reference()));
        }
        Ok((index, assignment))
    }

    /// Re-queue open work or a stopped completion with a verified intake.
    pub fn requeue_issue(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let (index, row) = self.requeue_target(key)?;
        let assignment = row.map(Assignment::from_intake);
        let item = &mut self.items[index];
        if let Some(assignment) = assignment {
            assignment.apply(item);
        }
        item.return_to_ready();
        self.refresh_ready_labels();
        Ok(())
    }

    pub fn can_requeue(&self, key: &WorkKey) -> bool {
        self.requeue_target(key).is_ok()
    }

    /// Whether the last sync that listed issue `key` said the tracker completed it, or
    /// the queue shows it in Done as such.
    fn tracker_completed(&self, key: &WorkKey) -> bool {
        self.closed_work.contains_key(key)
            || self
                .work_item(key)
                .is_some_and(WorkQueueItem::completed_in_tracker)
    }

    /// Promotes an unmatched issue into `ReadyForAgents` using the current intakes.
    pub fn queue_unmatched_issue(&mut self, key: &WorkKey) -> Result<(), WorkQueueError> {
        let idx = self
            .unmatched_issues
            .iter()
            .position(|issue| issue.work_key == *key)
            .ok_or(WorkQueueError::IssueNotFound(key.number))?;

        let unmatched = self.unmatched_issues.remove(idx);
        let reason = if self.skipped_work.remove(key) {
            "skipped"
        } else if self.manual_start_warning(key).is_some() {
            "author_not_trusted"
        } else {
            "no_matching_intake"
        };
        log::info!(target: "bruk::work_queue",
            "work_queue.unmatched.queued_by_hand project={:?} source={} kind={} issue={} reason={reason}",
            self.project_name, key.source_id.as_str().escape_debug(), key.kind.as_str(), key.number);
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
        let assignment = self
            .assignment(key, &synthetic_issue, &ProviderMatches::default())
            .unwrap_or_else(Assignment::manual);
        let primary_label = self.pick_primary_badge(&synthetic_issue, Some(&assignment));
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
            workflow_name: assignment.workflow,
            intake_id: assignment.id,
            run_routing: None,
            matched_rule: assignment.description,
            stage: WorkQueueStage::ReadyForAgents,
            run_outcome: None,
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
        let issue = self.issue_from_item(&next).with_label("agent-ready");
        self.assignment(&next.work_key, &issue, &ProviderMatches::default())?
            .apply(&mut next);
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
            if item.stage != WorkQueueStage::Done && !self.tracker_completed(&item.work_key) {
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
        self.forget_issues_out_of_sight(scope);
    }

    /// Reconcile only pairs whose enabled intakes changed. A settings edit is
    /// not a fresh listing, so it cannot introduce work or retire run records.
    pub fn reconcile_intakes(&mut self, previous: &ProjectIntakes, current: &ProjectIntakes) {
        fn enabled(
            rows: &ProjectIntakes,
        ) -> BTreeMap<(&ProjectSourceId, WorkKind), Vec<factory_types::ProjectIntake>> {
            let mut pairs = BTreeMap::new();
            for row in rows.iter().filter(|row| row.enabled) {
                pairs
                    .entry((&row.source_id, row.kind))
                    .or_insert_with(Vec::new)
                    .push(row.for_routing());
            }
            pairs
        }
        self.intakes = current.clone();
        let before = enabled(previous);
        let after = enabled(current);
        if before == after {
            return;
        }
        for &(source_id, kind) in before.keys().filter(|pair| !after.contains_key(*pair)) {
            let scope = ListingScope { source_id, kind };
            self.clear_waiting_work(scope);
        }

        // The searches were for the filters as they were.
        self.source_matches.retain(|key, _| {
            let pair = (&key.source_id, key.kind);
            before.get(&pair) == after.get(&pair)
        });

        // Include hand-queued and unmatched work so a run started before
        // the next sync also observes the edited settings.
        for (key, issue) in &self.issue_snapshots {
            let pair = (&key.source_id, key.kind);
            if before.get(&pair) != after.get(&pair)
                && !matches!(self.closed_work.get(key), Some(ClosedWork::Excluded))
            {
                let winner = IntakeWinner::from_snapshot(current, &key.source_id, issue, |row| {
                    Self::intake_eligible(self.closed_work.get(key), row)
                });
                self.intake_winners.insert(key.clone(), winner);
            }
        }

        let mut kept = Vec::with_capacity(self.items.len());
        for mut item in std::mem::take(&mut self.items) {
            let key = &item.work_key;
            let pair = (&key.source_id, key.kind);
            if before.get(&pair) == after.get(&pair) {
                kept.push(item);
                continue;
            }
            if let Some(routing) = &mut item.run_routing
                && let Some(IntakeWinner::Verified(id)) = self.intake_winners.get(key)
            {
                routing.observed_intake_id = *id;
            }
            if let Some(ClosedWork::Done {
                repeat, tracker, ..
            }) = self.closed_work.get_mut(key)
            {
                // Wait for verification under the new settings before allowing another run.
                *repeat = None;
                if item.stage == WorkQueueStage::ReadyForAgents {
                    item.mark_done(tracker);
                }
                kept.push(item);
                continue;
            }
            if item.stage != WorkQueueStage::ReadyForAgents {
                kept.push(item);
                continue;
            }
            if item.matched_rule.starts_with("manual override") {
                kept.push(item);
                continue;
            }
            // Demo cards have no provider snapshot to recheck.
            let snapshot = self.snapshot(key);
            let failure = snapshot.and_then(|issue| self.author_failure(key, issue));
            let issue = snapshot
                .cloned()
                .unwrap_or_else(|| self.issue_from_item(&item));
            if (failure.is_none() || self.queued_by_hand(&item))
                && let Some(assignment) = self.assignment(key, &issue, &ProviderMatches::default())
            {
                assignment.apply(&mut item);
            } else if self.queued_by_hand(&item) {
                Assignment::manual().apply(&mut item);
            } else {
                let filters = current.common_filters(&key.source_id, key.kind);
                let reason = failure
                    .or_else(|| {
                        self.filter_failure(key, &issue, &filters, &ProviderMatches::default())
                    })
                    .unwrap_or_else(|| "No matching intake".into());
                self.unmatched_details
                    .insert(key.clone(), (item.description, item.issue_url));
                self.unmatched_issues.insert(
                    0,
                    UnmatchedIssue {
                        work_key: item.work_key,
                        key: item.key,
                        title: item.title,
                        labels: issue.labels,
                        reason,
                    },
                );
                continue;
            }
            kept.push(item);
        }
        self.items = kept;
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

fn issue_description(issue: &Issue) -> String {
    if issue.body.trim().is_empty() {
        "No description provided.".to_owned()
    } else {
        issue.body.clone()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn intake(workflow: &str, labels: &[&str]) -> ProjectIntake {
        let mut row = ProjectIntake::new(workflow, sample_issue(0).source_id, WorkKind::Issue);
        row.workflow_name = Some(workflow.into());
        row.filters = labels
            .iter()
            .map(|label| IssueFilterClause::label(*label))
            .collect();
        row
    }

    fn configure(queue: &mut ProjectWorkQueue, rows: Vec<ProjectIntake>) {
        let previous = queue.intakes.clone();
        queue.reconcile_intakes(&previous, &ProjectIntakes::try_from(rows).unwrap());
    }

    #[test]
    fn changing_an_account_keeps_a_verified_remote_match_with_its_winner() {
        let mut queue = ProjectWorkQueue::empty("app");
        let mut first = intake("Fix issue", &[]);
        first
            .filters
            .push(IssueFilterClause::raw("remote", "engineering", false));
        let other = intake("Fallback", &[]);
        configure(&mut queue, vec![first.clone(), other.clone()]);
        let issue = labeled_issue(1, &[]);
        let listing = IntakeListing::read(&[first.clone(), other.clone()], |_| {
            Ok(IssueList::new("repo", vec![issue.clone()]).with_server_filtered(true))
        })
        .unwrap();
        queue.apply_intake_listing(&first.source_id, WorkKind::Issue, "github", &listing);
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().intake_id,
            Some(first.id)
        );
        let before = queue.items.clone();
        first
            .accounts
            .insert(factory_types::default_provider(), "work".into());
        configure(&mut queue, vec![first.clone(), other]);
        assert_eq!(queue.items, before);
        assert_eq!(queue.intakes.get(first.id), Some(&first));
    }

    /// A queue whose intake sends every issue to Fix issue, with issues 1 to `count` started.
    fn queue_with_started_issues(count: u32) -> ProjectWorkQueue {
        let mut queue = ProjectWorkQueue::empty("app");
        configure(&mut queue, vec![intake("Fix issue", &[])]);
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
        queue.tracker_name = "Acme Issues".to_owned();
        assert_eq!(queue.tracker_short_label(), "Acme");
        queue.tracker_name = "It's a Plan".to_owned();
        assert_eq!(queue.tracker_short_label(), "It's a Plan");
    }

    #[test]
    fn finished_runs_move_their_items_out_of_in_progress() {
        let mut queue = queue_with_started_issues(3);
        assert_eq!(queue.busy_slots(), 3);
        for (number, outcome, label) in [
            (1, QueueRunOutcome::Succeeded, "succeeded"),
            (2, QueueRunOutcome::Failed, "failed"),
            (3, QueueRunOutcome::Stopped, "stopped"),
        ] {
            let key = sample_issue(number);
            let run = queue.work_item(&key).unwrap().run_number.unwrap();
            assert!(!queue.finish_item_run(&key, run + 10, outcome));
            assert!(queue.finish_item_run(&key, run, outcome));
            assert!(!queue.finish_item_run(&key, run, QueueRunOutcome::Failed));
            let saved = serde_json::to_string(&queue).unwrap();
            queue = serde_json::from_str(&saved).unwrap();
            let item = queue.work_item(&key).unwrap();
            assert_eq!(item.stage, WorkQueueStage::WorkedOn);
            assert_eq!(item.run_number, Some(run));
            assert_eq!(item.run_outcome, Some(outcome));
            assert_eq!(item.status_text, format!("Run #{run} {label}"));
            assert!(!item.completed_in_tracker());
            assert!(queue.can_requeue(&key));
            if outcome != QueueRunOutcome::Failed {
                assert!(!queue.retry_item_run(&key, run));
            }
        }
        assert_eq!(queue.busy_slots(), 0);
        assert_eq!(queue.waiting_count(), 0);
    }

    #[test]
    fn stopped_work_requires_a_new_winner_or_manual_requeue_even_after_reload() {
        for done in [false, true] {
            let mut queue = ProjectWorkQueue::empty("app");
            let rows = ["review", "needs-fixes", "publish"].map(|label| {
                let mut row = intake(label, &[label]);
                row.accept_done = true;
                row.include_already_completed = true;
                row
            });
            configure(&mut queue, rows.to_vec());
            let key = sample_issue(1);
            let sync = |queue: &mut ProjectWorkQueue, labels: &[&str]| {
                let issue = labeled_issue(1, labels);
                queue
                    .apply_issues("web", &[if done { completed(issue) } else { issue }])
                    .newly_queued
            };
            let reload = |queue: ProjectWorkQueue| {
                let mut saved: ProjectWorkQueue =
                    serde_json::from_slice(&serde_json::to_vec(&queue).unwrap()).unwrap();
                saved.intakes = queue.intakes;
                saved
            };
            sync(&mut queue, &["review"]);
            let first = queue.start_issue(&key).unwrap();
            queue.stop_in_progress(&key).unwrap();
            queue = reload(queue);
            assert!(queue.can_requeue(&key));
            for labels in [&["review"][..], &[], &["review", "other"]] {
                assert!(sync(&mut queue, labels).is_empty());
                let item = queue.work_item(&key).unwrap();
                assert_eq!(item.stage, WorkQueueStage::WorkedOn);
                assert_eq!(item.run_number, Some(first));
                assert_eq!(item.run_outcome, Some(QueueRunOutcome::Stopped));
                assert_eq!(queue.snapshot(&key).unwrap().is_completed(), done);
                assert!(!queue.automatic_start_allowed(item));
            }
            queue.requeue_issue(&key).unwrap();
            let second = queue.start_issue(&key).unwrap();
            assert_ne!(first, second);
            // A change already seen when Stop is pressed must not undo it.
            assert!(sync(&mut queue, &["needs-fixes"]).is_empty());
            queue.stop_in_progress(&key).unwrap();
            queue = reload(queue);
            assert!(sync(&mut queue, &["needs-fixes"]).is_empty());
            assert!(queue.can_requeue(&key));
            let mut edited = rows.to_vec();
            edited[2].filters.clear();
            edited.rotate_right(1);
            configure(&mut queue, edited);
            queue = reload(queue);
            assert!(sync(&mut queue, &["needs-fixes"]).is_empty());
            configure(&mut queue, rows.to_vec());
            assert!(sync(&mut queue, &["needs-fixes"]).is_empty());
            assert_eq!(sync(&mut queue, &["publish"]), std::slice::from_ref(&key));
            let item = queue.work_item(&key).unwrap();
            assert_eq!(item.workflow_name, "publish");
            assert_eq!(item.run_outcome, None);
            assert!(queue.automatic_start_allowed(item));
            assert!(sync(&mut queue, &["publish"]).is_empty());
        }
    }

    #[test]
    fn manual_stop_waits_for_explicit_requeue_across_sync_and_reload() {
        let mut queue = queue_with_started_issues(1);
        let key = sample_issue(1);
        let run = queue.work_item(&key).unwrap().run_number.unwrap();
        let intakes = queue.intakes.clone();
        queue.stop_in_progress(&key).unwrap();
        queue = serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        queue.intakes = intakes;
        queue.apply_issues("acme/app", &[labeled_issue(1, &[])]);
        let item = queue.work_item(&key).unwrap();
        assert_eq!(item.run_outcome, Some(QueueRunOutcome::Stopped));
        assert!(!queue.automatic_start_allowed(item));
        assert_eq!(
            queue.start_next_queued(),
            Err(WorkQueueError::NoQueuedIssues)
        );
        queue.requeue_issue(&key).unwrap();
        let item = queue.work_item(&key).unwrap();
        assert_eq!((item.run_number, item.run_outcome), (None, None));
        assert!(queue.automatic_start_allowed(item));
        let next = queue.start_issue(&key).unwrap();
        assert!(!queue.finish_item_run(&key, run, QueueRunOutcome::Stopped));
        assert!(queue.finish_item_run(&key, next, QueueRunOutcome::Succeeded));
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
        assert_eq!(item.run_outcome, None);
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
        assert_eq!(queue.next_check_timing(true, in_three), None);

        let run = queue
            .work_item(&sample_issue(1))
            .unwrap()
            .run_number
            .unwrap();
        assert!(queue.finish_item_run(&sample_issue(1), run, QueueRunOutcome::Succeeded));
        assert_eq!(
            queue.starts_label(true, in_three),
            "At the next check (in 3 min)"
        );
        assert_eq!(
            queue.next_check_timing(true, in_three).as_deref(),
            Some("Next check in 3 min")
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
        assert_eq!(
            queue
                .next_check_timing(true, NextIssueCheck::Running)
                .as_deref(),
            Some("Checking now")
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
        assert_eq!(
            queue.next_check_timing(true, NextIssueCheck::NotScheduled),
            None
        );
        assert_eq!(
            queue.next_check_timing(false, NextIssueCheck::Running),
            None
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

        assert_eq!(queue.tracker_name, "GitHub");
        assert_eq!(queue.repo_slug, "acme/api-gateway");
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 3);
        assert_eq!(queue.stage_count(WorkQueueStage::InProgress), 2);
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsYou), 1);
        assert_eq!(queue.stage_count(WorkQueueStage::Done), 2);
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
            "Bugs → Fix issue, Docs → Docs refresh, Triage → Triage new issues"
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

        // Approval lets #318 continue without completing it.
        queue.approve_review(&sample_issue(318)).unwrap();
        assert_eq!(queue.stage_count(WorkQueueStage::NeedsYou), 0);
        assert_eq!(queue.stage_count(WorkQueueStage::Done), 2);
        assert_eq!(
            queue.work_item(&sample_issue(318)).unwrap().stage,
            WorkQueueStage::InProgress
        );
        assert_eq!(
            queue.work_item(&sample_issue(318)).unwrap().status_text,
            "Review approved"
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
    fn editing_intakes_rematches_queued_issues() {
        let mut queue = ProjectWorkQueue::for_project("api-gateway");
        configure(
            &mut queue,
            vec![
                intake("Triage new issues", &["bug"]),
                intake("Dependency upgrade", &[]),
            ],
        );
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
        queue.intakes = sample_intakes();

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
        let assigned = IssueFilterClause::standard(standard::ASSIGNEE, "@factory-bot", false);
        let allowed = IssueFilterClause::standard(standard::LABEL, "blocked", true);
        let mut urgent = intake("Urgent Bugfix", &[]);
        urgent.filters = vec![
            assigned.clone(),
            IssueFilterClause::label("bug"),
            allowed.clone(),
        ];
        let mut triage = intake("Agent Triage", &[]);
        triage.filters = vec![assigned, allowed.clone()];
        let mut release = intake("Release Prep", &[]);
        release.filters = vec![
            IssueFilterClause::standard(standard::MILESTONE, "v2.0", false),
            allowed,
        ];
        configure(&mut queue, vec![urgent, triage, release]);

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
            "Urgent Bugfix → Urgent Bugfix"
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
    fn discovery_omissions_keep_ready_work_even_on_complete_lists() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        configure(&mut queue, vec![intake("Fix issue", &["agent-ready"])]);
        let first = vec![
            ready_issue(1, "alice", Some("MEMBER")),
            ready_issue(2, "alice", Some("MEMBER")),
        ];
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub",
            &snapshot(first, true),
        );
        assert_eq!(queue.stage_count(WorkQueueStage::ReadyForAgents), 2);

        // #2 is missing from a sync that stopped early, so it may still be open: it stays.
        let diff = queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub",
            &snapshot(vec![ready_issue(1, "alice", Some("MEMBER"))], false),
        );
        assert_eq!(diff.ready_count, 2);
        assert!(queue.work_item(&sample_issue(2)).is_some());

        // A complete list can still have a limited lookback.
        let diff = queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub",
            &snapshot(vec![ready_issue(1, "alice", Some("MEMBER"))], true),
        );
        assert_eq!(diff.ready_count, 2);
        assert!(queue.work_item(&sample_issue(2)).is_some());
    }

    #[test]
    fn omissions_preserve_snapshots_and_unmatched_details() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        configure(&mut queue, vec![intake("Fix issue", &["agent-ready"])]);
        let unlabeled = |number| {
            let mut issue = ready_issue(number, "alice", Some("MEMBER"));
            issue.labels = Vec::new();
            issue
        };
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub",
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
            "GitHub",
            &snapshot(vec![unlabeled(3)], false),
        );
        assert_eq!(recorded(&queue), (vec![1, 2, 3, 4], vec![3, 4]));

        // A complete list leaves the same missing keys untouched.
        queue.apply_issue_list(
            &ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
            WorkKind::Issue,
            "GitHub",
            &snapshot(vec![unlabeled(3)], true),
        );
        assert!(queue.work_item(&sample_issue(2)).is_some());
        assert_eq!(recorded(&queue), (vec![1, 2, 3, 4], vec![3, 4]));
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
            run_routing: None,
            matched_rule: "ad-hoc → Release prep".to_owned(),
            stage: WorkQueueStage::ReadyForAgents,
            run_outcome: None,
            run_number: None,
            status_text: "Queued".to_owned(),
            agent_provider: None,
            issue_url: String::new(),
            completed_at: None,
        };
        let among_the_issues = WorkQueueItem {
            work_key: sample_issue(3),
            stage: WorkQueueStage::Done,
            run_number: Some(9),
            issue_url: "https://github.com/acme/my-app/issues/3".to_owned(),
            ..numbered.clone()
        };
        let issue = WorkQueueItem {
            work_key: sample_issue(5),
            title: "Issue 5".to_owned(),
            description: "Something to fix.".to_owned(),
            intake_id: None,
            run_routing: None,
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
        configure(&mut queue, vec![intake("Fix issue", &["agent-ready"])]);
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
        configure(&mut queue, vec![intake("Fix issue", &["agent-ready"])]);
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
                .is_none_or(|item| item.stage != WorkQueueStage::Done)
        }));
    }

    #[test]
    fn rule_changes_send_ready_issues_that_no_longer_qualify_back_to_unmatched() {
        let mut queue = ProjectWorkQueue::empty("my-app");
        configure(
            &mut queue,
            vec![intake("Fix issue", &["agent-ready", "bug"])],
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
        configure(
            &mut queue,
            vec![intake("Docs refresh", &["agent-ready", "docs"])],
        );
        assert!(queue.work_item(&sample_issue(1)).is_none());
        assert_eq!(queue.unmatched_issues[0].work_key.number, 1);
        assert_eq!(queue.unmatched_issues[0].reason, "Missing label docs");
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
        configure(
            &mut queue,
            vec![
                intake("Docs refresh", &["ready-for-bot", "docs"]),
                intake("Fix issue", &["ready-for-bot"]),
            ],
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
            "Unassigned"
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
        configure(&mut queue, vec![intake("Fix issue", &[])]);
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
        configure(&mut queue, vec![intake("Fix issue", &[])]);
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
        configure(
            &mut queue,
            vec![intake("Docs refresh", &["docs"]), intake("Fix issue", &[])],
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
        // As GitHub's descriptor names them.
        queue
            .source_rules
            .entry(sample_issue(1).source_id)
            .or_default()
            .trusted_authors = "members and collaborators".to_owned();
        configure(&mut queue, vec![intake("Fix issue", &[])]);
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
        assert_eq!(diff.queued, [1, 2]);
        assert_eq!(
            diff.unmatched,
            [3, 4, 5, 6].map(|number| (number, "author_not_trusted"))
        );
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

        assert_eq!(
            queue.manual_start_warning(&sample_issue(4)).as_deref(),
            Some("Opened by @stranger, not one of the project's members and collaborators")
        );
        assert!(queue.manual_start_warning(&sample_issue(1)).is_none());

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
        queue
            .source_rules
            .entry(sample_issue(1).source_id)
            .or_default()
            .trusted_authors_only = false;
        let diff = queue.apply_issues("acme/my-app", &demoted);
        assert_eq!(diff.newly_queued, [2, 3, 5, 6].map(sample_issue));
        assert!(queue.manual_start_warning(&sample_issue(4)).is_none());
        assert!(queue.unmatched_issues.is_empty());
    }

    #[test]
    fn untrusted_authors_are_named_in_the_sources_words() {
        let mut queue = ProjectWorkQueue::empty("plan");
        configure(&mut queue, vec![intake("Fix issue", &[])]);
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
        queue.apply_issues("acme.MKT", &issues);
        assert_eq!(
            reasons(&queue),
            [
                "Opened by @mallory, not one of the project's trusted authors",
                "Opened by someone not among the project's trusted authors",
            ]
        );

        queue
            .source_rules
            .entry(sample_issue(1).source_id)
            .or_default()
            .trusted_authors = "board members".to_owned();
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
        assert!(loaded.source_rules.is_empty());
    }

    /// `issue`, completed in the tracker on 5 December.
    fn completed(issue: Issue) -> Issue {
        issue.with_completed_at("2026-12-05T14:49:59Z")
    }

    /// A queue that takes issues labeled agent-ready and sends bugs to Fix issue, with no
    /// fallback, so any other issue waits in Unmatched.
    fn completing_queue() -> ProjectWorkQueue {
        let mut queue = ProjectWorkQueue::empty("my-app");
        for (source, kind) in [
            ("itsaplan", WorkKind::Issue),
            ("team:repo", WorkKind::Issue),
            ("team:repo", WorkKind::PullRequest),
            ("marketing", WorkKind::Issue),
        ] {
            let mut row = intake("Fix issue", &["agent-ready", "bug"]);
            row.name = format!("{source} {kind:?}");
            row.source_id = ProjectSourceId::new(source);
            row.kind = kind;
            queue.intakes.add(row).unwrap();
        }
        let mut docs = intake("Docs", &["agent-ready", "docs"]);
        docs.source_id = plan_issue(0).source_id;
        queue.intakes.add(docs).unwrap();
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
        let intakes = queue.intakes;
        let mut queue: ProjectWorkQueue = serde_json::from_str(&saved).unwrap();
        queue.intakes = intakes;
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
            if key.kind == WorkKind::PullRequest {
                issue = issue.with_pull_request(factory_module_api::issues::PullRequest::new(
                    "fix",
                    "main",
                    "abc",
                    false,
                    "refs/pull/12/head",
                ));
            }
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
        let intakes = queue.intakes;
        let mut queue: ProjectWorkQueue = serde_json::from_str(&saved).unwrap();
        queue.intakes = intakes;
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

    #[test]
    fn empty_listing_preserves_waiting_work_and_tracker_completions() {
        let mut queue = completing_queue();
        let repo = ProjectSourceId::new("team:repo");
        let other = ProjectSourceId::new("marketing");
        for (source, kind) in [
            (&other, WorkKind::Issue),
            (&repo, WorkKind::PullRequest),
            (&repo, WorkKind::Issue),
        ] {
            let issues = [bug(1), bug(2), completed(bug(3)), bug(4)]
                .into_iter()
                .map(|issue| {
                    if kind == WorkKind::PullRequest {
                        issue.with_pull_request(factory_module_api::issues::PullRequest::new(
                            "fix",
                            "main",
                            "abc",
                            false,
                            "refs/pull/1/head",
                        ))
                    } else {
                        issue
                    }
                })
                .collect();
            let diff = queue.apply_issue_list(source, kind, "Tracker", &snapshot(issues, true));
            assert_eq!(diff.ready_count, 3);
            queue
                .skip_issue(&WorkKey::new(source.clone(), kind, 2))
                .unwrap();
            let key = WorkKey::new(source.clone(), kind, 4);
            let run = queue.start_issue(&key).unwrap();
            assert!(queue.finish_item_run(&key, run, QueueRunOutcome::Succeeded));
        }

        // An empty page invalidates only this pair's verification evidence.
        let mut expected = queue.clone();
        expected
            .verified_work
            .retain(|key| key.source_id != repo || key.kind != WorkKind::Issue);
        let diff =
            queue.apply_issue_list(&repo, WorkKind::Issue, "Tracker", &snapshot(vec![], true));
        assert_eq!((diff.ready_count, diff.unmatched_count), (1, 1));
        assert_eq!(queue, expected);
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
            .items_in_stage(WorkQueueStage::Done)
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
            WorkQueueStage::Done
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
        assert_eq!(queue.items[..2], before[..2]);
        assert_eq!(
            queue.work_item(&plan_issue(1)).unwrap().run_number,
            Some(first_run)
        );
        assert_eq!(
            queue.work_item(&plan_issue(2)).unwrap().stage,
            WorkQueueStage::NeedsYou
        );
        let loaded: ProjectWorkQueue =
            serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        let finished = loaded.work_item(&plan_issue(3)).unwrap();
        assert!(finished.completed_in_tracker());
        assert_eq!(
            finished.completed_at.as_deref(),
            Some("2026-12-05T14:49:59Z")
        );
        assert_eq!(finished.run_number, Some(finished_run));
        assert_eq!(finished.run_outcome, Some(QueueRunOutcome::Succeeded));
        assert_eq!(finished.status_text, "Completed in It's a Plan · Dec 5");

        // Nothing re-queues the finished issue, which the tracker completed.
        assert!(!queue.can_requeue(&plan_issue(3)));
        assert_eq!(
            queue.requeue_issue(&plan_issue(3)),
            Err(WorkQueueError::IssueCompleted("#3".to_owned()))
        );

        // Out of the source's window, the finished run stays in Done.
        let before = queue.items.clone();
        sync_from_plan(&mut queue, Vec::new(), true);
        assert_eq!(queue.items, before);
    }

    #[test]
    fn a_merge_needs_a_repository_and_a_date_and_survives_discovery_changes() {
        use factory_module_api::issues::{PullRequest, TrackerState};
        let mut queue = completing_queue();
        let source = ProjectSourceId::new("team:repo");
        let kind = WorkKind::PullRequest;
        let merged = Issue::new(5, "Review", "https://github.com/Acme/App/pull/5")
            .with_pull_request(PullRequest::new(
                "fix",
                "main",
                "abc",
                false,
                "refs/pull/5/head",
            ))
            .with_tracker_state(TrackerState::new("merged", "Merged", true));
        queue.apply_issue_list(
            &source,
            kind,
            "GitHub",
            &snapshot(vec![merged.clone()], true),
        );
        assert!(!queue.merge_history().complete());
        assert!(queue.merge_history().confirmed.is_empty());

        let dated = completed(merged);
        queue.apply_issue_list(
            &source,
            kind,
            "GitHub",
            &snapshot(vec![dated.clone()], true),
        );
        let history = queue.merge_history();
        assert!(history.complete());
        assert_eq!(history.confirmed["acme/app"].len(), 1);
        queue.apply_issue_list(&source, kind, "GitHub", &snapshot(vec![], true));
        assert_eq!(queue.merge_history(), history);

        let mut legacy = completing_queue();
        legacy
            .issue_snapshots
            .insert(WorkKey::new(source, kind, 5), dated);
        assert_eq!(legacy.merge_history().confirmed, history.confirmed);
        assert!(!legacy.merge_history().complete());
        let mut missing = completed(
            bug(6)
                .with_pull_request(PullRequest::new("fix", "main", "abc", false, "ref"))
                .with_tracker_state(TrackerState::new("merged", "Merged", true)),
        );
        missing.url.clear();
        assert!(!MergeHistory::default().observe(&missing, ""));
    }

    #[test]
    fn merge_history_is_partial_while_a_closed_pull_waits_its_turn() {
        use factory_module_api::issues::{PullRequest, TrackerState};
        let mut queue = completing_queue();
        let source = ProjectSourceId::new("team:repo");
        let kind = WorkKind::PullRequest;
        let pull = |n: u32, state: &str| {
            let url = format!("https://github.com/Acme/App/pull/{n}");
            completed(Issue::new(n, "Review", url))
                .with_pull_request(PullRequest::new("fix", "main", "abc", false, "ref"))
                .with_tracker_state(TrackerState::new(state, state, true))
        };
        // Every pull request as the tracker has it now.
        let mut tracker: BTreeMap<u32, Issue> = (1..=21)
            .map(|n| (n, pull(n, "closed")))
            .chain((22..=60).map(|n| (n, pull(n, "merged"))))
            .collect();
        let all = snapshot(tracker.values().cloned().collect(), true);
        queue.apply_issue_list(&source, kind, "GitHub", &all);
        assert!(queue.merge_history().complete());

        // One sync whose list leaves out all of them: what it looked up, whether the history is
        // complete and whether it has #1.
        let sync = |queue: &mut ProjectWorkQueue, tracker: &BTreeMap<u32, Issue>| {
            let mut turns = queue.begin_source_sync(&source).closed(kind);
            let mut numbers = turns.numbers().to_vec();
            numbers.retain(|number| turns.take(*number));
            let found = numbers.iter().map(|n| tracker[n].clone()).collect();
            queue.apply_issue_list(&source, kind, "GitHub", &snapshot(found, true));
            queue.finish_closed_checks(&source, kind, &turns);
            let history = queue.merge_history();
            let has_first = history.confirmed["acme/app"].contains_key(&1);
            (numbers, history.complete(), has_first)
        };
        let down = |from: u32, to: u32| (to..=from).rev().collect::<Vec<_>>();

        // #1 is reopened and merged unseen, and waits its turn.
        tracker.insert(1, pull(1, "merged"));
        assert_eq!(sync(&mut queue, &tracker), (down(21, 2), false, false));
        assert_eq!(
            sync(&mut queue, &tracker),
            ([down(1, 1), down(21, 3)].concat(), false, true)
        );
        // A merge is final, so merged ones take no turns and none of the rest has to wait.
        assert_eq!(
            sync(&mut queue, &tracker),
            ([down(2, 2), down(21, 3)].concat(), true, true)
        );

        // A new choice of what counts as done still reaches all of them. One it couldn't read
        // is shown by the old choice, so it goes on taking turns.
        queue
            .source_rules
            .entry(source.clone())
            .or_default()
            .completion_states
            .insert(kind, BTreeSet::from(["closed".into()]));
        queue.check_all_closed_work(&source, kind);
        let mut turns = queue.begin_source_sync(&source).closed(kind);
        assert_eq!(turns.numbers().len(), 60);
        assert!(turns.numbers().to_vec().into_iter().all(|n| turns.take(n)));
        for _ in 0..2 {
            let mut turns = queue.begin_source_sync(&source).closed(kind);
            for number in turns.numbers().to_vec() {
                turns.fail(number);
            }
            queue.finish_closed_checks(&source, kind, &turns);
        }
        let turns = queue.begin_source_sync(&source).closed(kind);
        assert_eq!(turns.numbers().len(), 60);
    }

    #[test]
    fn merged_only_removes_closed_pulls_after_their_runs_and_rechecks_them() {
        use factory_module_api::issues::{PullRequest, TrackerState};
        let mut queue = completing_queue();
        let source = ProjectSourceId::new("team:repo");
        let kind = WorkKind::PullRequest;
        queue
            .source_rules
            .entry(source.clone())
            .or_default()
            .completion_states
            .insert(kind, BTreeSet::from(["merged".into()]));
        let key = |n| WorkKey::new(source.clone(), kind, n);
        let pull = |n, state: &str| {
            bug(n)
                .with_pull_request(PullRequest::new(
                    "fix",
                    "main",
                    "abc",
                    false,
                    "refs/pull/1/head",
                ))
                .with_tracker_state(TrackerState::new(state, state, state != "open"))
        };
        let sync = |queue: &mut ProjectWorkQueue, issues| {
            queue.apply_issue_list(&source, kind, "GitHub", &snapshot(issues, true))
        };
        sync(
            &mut queue,
            vec![pull(1, "open"), pull(2, "open"), pull(3, "open")],
        );
        let run = queue.start_issue(&key(1)).unwrap();
        let diff = sync(
            &mut queue,
            vec![
                completed(pull(1, "closed")),
                pull(2, "closed"),
                pull(3, "merged"),
            ],
        );
        assert_eq!(diff.total_open, 0);
        assert!(queue.known_work().is_empty());
        assert_eq!(
            queue.work_item(&key(1)).unwrap().stage,
            WorkQueueStage::InProgress
        );
        assert!(queue.work_item(&key(2)).is_none());
        assert!(queue.unmatched_issues.is_empty());
        assert_eq!(done_numbers(&queue), [3]);
        assert!(queue.finish_item_run(&key(1), run, QueueRunOutcome::Succeeded));
        assert!(queue.work_item(&key(1)).is_none());
        assert_eq!(
            queue.tracked_keys(&source),
            BTreeSet::from([key(1), key(2), key(3)])
        );
        let diff = sync(&mut queue, vec![pull(1, "open"), pull(2, "open")]);
        assert_eq!(diff.newly_queued, [key(1), key(2)]);
    }

    #[test]
    fn completed_items_repeat_only_on_sync_without_overlapping_queued_or_held_runs() {
        let mut queue = ProjectWorkQueue::empty("app");
        let mut recent = intake("Recent", &[]);
        recent.accept_done = true;
        recent.accept_done_since_ms = Some(
            chrono::DateTime::parse_from_rfc3339("2026-12-06T00:00:00Z")
                .unwrap()
                .timestamp_millis(),
        );
        let mut history = intake("History", &[]);
        history.accept_done = true;
        history.include_already_completed = true;
        configure(&mut queue, vec![intake("Open", &[]), recent, history]);
        let sync = |queue: &mut ProjectWorkQueue| {
            queue.apply_issues(
                "web",
                &[
                    completed(bug(1)),
                    bug(2).with_completed_at("2026-12-05T23:30:00-01:00"),
                ],
            )
        };
        let key = sample_issue(1);
        assert_eq!(
            sync(&mut queue).newly_queued,
            [key.clone(), sample_issue(2)]
        );
        assert_eq!(queue.items[0].workflow_name, "History");
        assert_eq!(queue.items[1].workflow_name, "Recent");
        assert!(sync(&mut queue).newly_queued.is_empty());
        assert_eq!(queue.waiting_count(), 2);
        let (started, number) = queue.start_next_queued().unwrap();
        assert_eq!(started, key);
        assert!(sync(&mut queue).newly_queued.is_empty());
        assert!(queue.mark_item_run_held(&key, number, "Frozen"));
        assert!(sync(&mut queue).newly_queued.is_empty());
        assert_eq!(queue.items[0].run_number, Some(number));
        assert!(queue.finish_item_run(&key, number, QueueRunOutcome::Succeeded));
        assert_eq!(queue.items[0].stage, WorkQueueStage::Done);
        assert!(!queue.automatic_start_allowed(&queue.items[0]));
        assert_eq!(sync(&mut queue).newly_queued, std::slice::from_ref(&key));
        assert!(queue.automatic_start_allowed(&queue.items[0]));
        let next = queue.start_issue(&key).unwrap();
        assert_ne!(next, number);
        queue.hold_unstarted_item_for_setup(&key, "Sign in");
        assert!(sync(&mut queue).newly_queued.is_empty());
        assert_eq!(queue.items[0].stage, WorkQueueStage::NeedsSetup);
    }

    #[test]
    fn undated_custom_completion_repeats_after_an_observed_transition_only() {
        use factory_module_api::issues::TrackerState;
        let mut queue = ProjectWorkQueue::empty("app");
        let mut recent = intake("Recent", &[]);
        recent.accept_done = true;
        configure(&mut queue, vec![intake("Open", &["open"]), recent]);
        let key = sample_issue(1);
        queue
            .source_rules
            .entry(key.source_id.clone())
            .or_default()
            .completion_states
            .insert(key.kind, BTreeSet::from(["review".into()]));
        let review = |n| bug(n).with_tracker_state(TrackerState::new("review", "Review", false));
        queue.apply_issues("web", &[bug(1).with_label("open"), review(2)]);
        let run = queue.start_issue(&key).unwrap();
        queue.finish_item_run(&key, run, QueueRunOutcome::Failed);
        let sync = |q: &mut ProjectWorkQueue| q.apply_issues("web", &[review(1), review(2)]);
        assert_eq!(sync(&mut queue).newly_queued, std::slice::from_ref(&key));
        assert_eq!(queue.work_item(&key).unwrap().workflow_name, "Recent");
        let run = queue.start_issue(&key).unwrap();
        queue.finish_item_run(&key, run, QueueRunOutcome::Succeeded);
        let mut saved: ProjectWorkQueue =
            serde_json::from_str(&serde_json::to_string(&queue).unwrap()).unwrap();
        saved.intakes = queue.intakes;
        saved.source_rules = queue.source_rules;
        assert_eq!(sync(&mut saved).newly_queued, [key]);
        assert_eq!(done_numbers(&saved), [2]);
    }

    #[test]
    fn held_run_uses_last_verified_column_after_reload_and_failed_verification() {
        use factory_module_api::issues::TrackerState;
        let mut queue = completing_queue();
        let key = plan_issue(1);
        queue
            .source_rules
            .entry(key.source_id.clone())
            .or_default()
            .completion_states
            .insert(key.kind, BTreeSet::from(["review".into()]));
        sync_from_plan(&mut queue, vec![bug(1)], true);
        let run = queue.start_issue(&key).unwrap();
        assert!(queue.mark_item_run_held(&key, run, "Frozen"));
        let held = queue.work_item(&key).unwrap().clone();
        let review = bug(1).with_tracker_state(TrackerState::new("review", "Review", false));
        sync_from_plan(&mut queue, vec![review], true);
        assert_eq!(queue.work_item(&key), Some(&held));

        let saved = serde_json::to_string(&queue).unwrap();
        let intakes = queue.intakes;
        let mut queue: ProjectWorkQueue = serde_json::from_str(&saved).unwrap();
        queue.intakes = intakes;
        queue.begin_source_sync(&key.source_id);
        queue.tracker_name = "GitHub".into();
        assert!(queue.finish_item_run(&key, run, QueueRunOutcome::Failed));
        let done = queue.work_item(&key).unwrap();
        assert!(done.completed_in_tracker());
        assert_eq!(done.completed_at, None);
        assert_eq!(done.status_text, "Completed in It's a Plan");
        assert_eq!(done.run_outcome, Some(QueueRunOutcome::Failed));
        assert_eq!(done.run_number, Some(run));
        assert!(!queue.retry_item_run(&key, run));

        let docs = labeled_issue(1, &["agent-ready", "docs"]);
        assert_eq!(
            sync_from_plan(&mut queue, vec![docs], true).newly_queued,
            std::slice::from_ref(&key)
        );
        let reopened = queue.work_item(&key).unwrap();
        assert_eq!(reopened.workflow_name, "Docs");
        assert_eq!(reopened.run_number, None);
        assert_eq!(reopened.run_outcome, None);
    }

    #[test]
    fn interrupted_and_unstarted_runs_do_not_requeue_verified_closures() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, (1..=4).map(bug).collect(), true);
        for n in 1..=4 {
            queue.start_issue(&plan_issue(n)).unwrap();
        }
        sync_from_plan(&mut queue, (1..=4).map(bug).map(completed).collect(), true);
        assert!(queue.hold_item_for_setup(&plan_issue(1), "locked"));
        assert!(queue.hold_unstarted_item_for_setup(&plan_issue(2), "locked"));
        assert!(queue.return_unstarted_item(&plan_issue(3)));
        assert!(queue.requeue_interrupted_runs(|_| false).is_empty());
        assert_eq!(done_numbers(&queue), [1, 2, 3, 4]);
        assert!(queue.items.iter().all(|item| item.run_number.is_none()));
    }

    #[test]
    fn reopening_while_waiting_cancels_deferred_completion() {
        let mut queue = completing_queue();
        let key = plan_issue(1);
        sync_from_plan(&mut queue, vec![bug(1)], true);
        let run = queue.start_issue(&key).unwrap();
        queue.work_item_mut(&key).unwrap().stage = WorkQueueStage::NeedsYou;
        sync_from_plan(&mut queue, vec![completed(bug(1))], true);
        sync_from_plan(&mut queue, vec![bug(1)], true);
        queue.approve_review(&key).unwrap();
        assert!(queue.finish_item_run(&key, run, QueueRunOutcome::Succeeded));
        assert_eq!(
            queue.work_item(&key).unwrap().stage,
            WorkQueueStage::WorkedOn
        );
    }

    /// A manual stop suppresses further runs through closure and reopening.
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
            WorkQueueStage::WorkedOn
        );
        assert_eq!(
            queue.start_issue(&plan_issue(1)),
            Err(WorkQueueError::InvalidStageTransition("#1".to_owned()))
        );
        assert_eq!(queue.start_next_queued().unwrap().0, plan_issue(2));
        assert_eq!(
            queue.start_next_queued(),
            Err(WorkQueueError::NoQueuedIssues)
        );

        sync_from_plan(&mut queue, vec![completed(bug(1))], true);
        let key = plan_issue(1);
        assert_eq!(
            queue.work_item(&key).unwrap().stage,
            WorkQueueStage::WorkedOn
        );
        assert!(!queue.can_requeue(&key));
        assert!(
            sync_from_plan(&mut queue, vec![bug(1)], true)
                .newly_queued
                .is_empty()
        );
        let stopped = queue.work_item(&key).unwrap();
        assert_eq!(stopped.stage, WorkQueueStage::WorkedOn);
        assert_eq!(stopped.run_outcome, Some(QueueRunOutcome::Stopped));
        assert!(!queue.automatic_start_allowed(stopped));
        assert!(queue.can_requeue(&key));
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
        queue
            .source_rules
            .entry(plan_issue(1).source_id)
            .or_default()
            .trusted_authors_only = false;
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

    #[test]
    fn omissions_keep_tracker_completions_and_worked_on_items() {
        let mut queue = completing_queue();
        sync_from_plan(&mut queue, vec![bug(1)], true);
        let run = queue.start_issue(&plan_issue(1)).unwrap();
        assert!(queue.finish_item_run(&plan_issue(1), run, QueueRunOutcome::Failed));
        sync_from_plan(
            &mut queue,
            vec![bug(1), completed(bug(2)), completed(bug(3))],
            true,
        );
        assert_eq!(done_numbers(&queue), [2, 3]);

        sync_from_plan(&mut queue, vec![completed(bug(3))], false);
        assert_eq!(done_numbers(&queue), [2, 3]);

        sync_from_plan(&mut queue, vec![completed(bug(3))], true);
        assert_eq!(done_numbers(&queue), [2, 3]);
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
            completed_status_text("GitHub", "2026-12-31"),
            "Completed in GitHub · Dec 31"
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
        queue.apply_issues("acme/my-app", &[completed(bug(1))]);
        assert_eq!(
            queue.work_item(&sample_issue(1)).unwrap().status_text,
            "Completed in the tracker · Dec 5"
        );
    }
}
