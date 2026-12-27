//! Ordered project intakes shared by settings and the work queue.

use std::collections::{BTreeMap, BTreeSet};

use factory_module_api::issues::{Issue, IssueFilterClause, IssueList};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::{AgentProviderId, ProjectSourceId, WorkKind};

/// Copied at launch so a fresh restart uses the same checkout policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutRetrySettings {
    pub retries: u8,
    pub delay_seconds: u8,
}

impl Default for CheckoutRetrySettings {
    fn default() -> Self {
        Self {
            retries: 3,
            delay_seconds: 10,
        }
    }
}

/// Independent of the intake's name, position and routing conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IntakeId(Uuid);

impl std::fmt::Display for IntakeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectIntake {
    pub id: IntakeId,
    pub name: String,
    pub source_id: ProjectSourceId,
    pub kind: WorkKind,
    pub filters: Vec<IssueFilterClause>,
    pub workflow_name: Option<String>,
    /// Per-provider local account choices. Never consulted when matching work.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<AgentProviderId, String>,
    pub enabled: bool,
    pub accept_done: bool,
    pub include_already_completed: bool,
    /// Start of the current period with both this intake and completed work enabled.
    pub accept_done_since_ms: Option<i64>,
    pub checkout_retries: u8,
    pub checkout_retry_delay_seconds: u8,
    pub failure_streak: u32,
    pub suspended: bool,
}

impl ProjectIntake {
    pub fn new(name: impl Into<String>, source_id: ProjectSourceId, kind: WorkKind) -> Self {
        Self {
            id: IntakeId(Uuid::new_v4()),
            name: name.into(),
            source_id,
            kind,
            filters: Vec::new(),
            workflow_name: None,
            accounts: BTreeMap::new(),
            enabled: true,
            accept_done: false,
            include_already_completed: false,
            accept_done_since_ms: None,
            checkout_retries: CheckoutRetrySettings::default().retries,
            checkout_retry_delay_seconds: CheckoutRetrySettings::default().delay_seconds,
            failure_streak: 0,
            suspended: false,
        }
    }

    fn update_completion_cutoff(&mut self, previous: Option<&Self>) {
        if !self.enabled || !self.accept_done {
            self.accept_done_since_ms = None;
            return;
        }
        if let Some(previous) = previous {
            self.accept_done_since_ms = previous.accept_done_since_ms;
        }
        self.accept_done_since_ms
            .get_or_insert_with(crate::current_unix_millis);
    }

    pub fn accepts_completion(&self, completed_ms: Option<i64>) -> bool {
        self.enabled
            && self.accept_done
            && (self.include_already_completed
                || completed_ms
                    .zip(self.accept_done_since_ms)
                    .is_some_and(|(at, since)| at >= since))
    }

    /// Changing a login must never invalidate a provider's search results or
    /// reclassify an item by trying to match it from a stale local snapshot.
    pub fn for_routing(&self) -> Self {
        Self {
            accounts: BTreeMap::new(),
            ..self.clone()
        }
    }

    /// Filter membership alone, before routing and completion rules.
    pub fn matches_filters(
        &self,
        issue: &Issue,
        mut source_matches: impl FnMut(IntakeId, &IssueFilterClause) -> bool,
    ) -> bool {
        self.filters.iter().all(|clause| {
            clause
                .matches(issue)
                .unwrap_or_else(|| source_matches(self.id, clause))
        })
    }

    /// Whether only the source can say if `issue` passes: every clause Bruk can check does.
    pub fn needs_source(&self, issue: &Issue) -> bool {
        let mut unknown = false;
        for clause in &self.filters {
            match clause.matches(issue) {
                Some(false) => return false,
                Some(true) => {}
                None => unknown = true,
            }
        }
        unknown
    }

    pub fn assigned_workflow(&self) -> Option<&str> {
        self.workflow_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IntakeError {
    #[error("intake name cannot be blank")]
    BlankName,
    #[error("intake source cannot be blank")]
    BlankSource,
    #[error("an intake named '{0}' already exists")]
    DuplicateName(String),
    #[error("intake '{0}' already exists")]
    DuplicateId(IntakeId),
    #[error("unknown intake '{0}'")]
    UnknownId(IntakeId),
    #[error("checkout retries must be between 0 and 5")]
    InvalidRetries,
    #[error("checkout retry delay must be between 10 and 60 seconds")]
    InvalidRetryDelay,
}

/// A winning intake owns the item even if a person must select its workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeRoute<'a> {
    Assigned {
        intake_id: IntakeId,
        workflow_name: &'a str,
    },
    Unassigned {
        intake_id: IntakeId,
    },
}

/// A single source and kind, including work that did not match any intake.
/// Provider evidence is scoped to this read and to the intake that requested it.
#[derive(Debug)]
pub struct IntakeListing {
    pub list: IssueList,
    pub matches: ProviderMatches,
}

#[derive(Debug, Default)]
pub struct ProviderMatches(BTreeMap<IntakeId, BTreeSet<u32>>);

impl ProviderMatches {
    pub fn contains(&self, id: IntakeId, number: u32) -> bool {
        self.0.get(&id).is_some_and(|hits| hits.contains(&number))
    }
}

impl FromIterator<(IntakeId, u32)> for ProviderMatches {
    fn from_iter<T: IntoIterator<Item = (IntakeId, u32)>>(hits: T) -> Self {
        let mut matches = Self::default();
        for (id, number) in hits {
            matches.0.entry(id).or_default().insert(number);
        }
        matches
    }
}

impl IntakeListing {
    /// Read a pair atomically. A failed search must never look like zero hits
    /// and hand work to an intake further down the list.
    pub fn read(
        rows: &[ProjectIntake],
        fetch: impl FnMut(&[IssueFilterClause]) -> Result<IssueList, String>,
    ) -> Result<Self, String> {
        Self::read_with_known(rows, fetch, std::iter::empty(), |_| None)
    }

    /// Verify known work outside the discovery window. For a complete page,
    /// include lookup results before deciding which provider filters to query.
    /// On partial pages, search hits can supply missing records themselves.
    pub fn read_with_known(
        rows: &[ProjectIntake],
        mut fetch: impl FnMut(&[IssueFilterClause]) -> Result<IssueList, String>,
        mut known: impl Iterator<Item = u32>,
        mut lookup: impl FnMut(u32) -> Option<Issue>,
    ) -> Result<Self, String> {
        let mut list = fetch(&[])?;
        let mut seen: BTreeSet<_> = list.issues.iter().map(|issue| issue.number).collect();
        let mut verify = |list: &mut IssueList, seen: &BTreeSet<u32>| {
            list.issues.extend(
                known
                    .by_ref()
                    .filter(|n| !seen.contains(n))
                    .filter_map(&mut lookup),
            );
        };
        if list.complete {
            verify(&mut list, &seen);
        }
        let mut matches = ProviderMatches::default();
        let mut uncertain = Vec::new();
        for row in rows {
            if row.filters.is_empty()
                || (list.complete && !list.issues.iter().any(|issue| row.needs_source(issue)))
            {
                continue;
            }
            let result = fetch(&row.filters).map_err(|error| format!("{} — {error}", row.name))?;
            if !result.server_filtered || !result.complete {
                uncertain.push(row);
            }
            for issue in result.issues {
                if result.server_filtered {
                    matches.0.entry(row.id).or_default().insert(issue.number);
                }
                if !list.complete && seen.insert(issue.number) {
                    list.issues.push(issue);
                }
            }
        }
        if !list.complete {
            verify(&mut list, &seen);
        }
        // Later queries can find candidates outside the base page. A partial
        // search proves membership for its hits only, never absence.
        for row in uncertain {
            if list
                .issues
                .iter()
                .any(|issue| row.needs_source(issue) && !matches.contains(row.id, issue.number))
            {
                return Err(format!(
                    "Could not verify all matches for intake '{}'",
                    row.name
                ));
            }
        }
        Ok(Self { list, matches })
    }
}

/// Validates saved rows and edits identically. Only the collection can change order.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<ProjectIntake>")]
pub struct ProjectIntakes(Vec<ProjectIntake>);

impl TryFrom<Vec<ProjectIntake>> for ProjectIntakes {
    type Error = IntakeError;

    fn try_from(rows: Vec<ProjectIntake>) -> Result<Self, Self::Error> {
        let mut intakes = Self::default();
        for row in rows {
            intakes.add(row)?;
        }
        Ok(intakes)
    }
}

impl ProjectIntakes {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &ProjectIntake> {
        self.0.iter()
    }

    pub fn get(&self, id: IntakeId) -> Option<&ProjectIntake> {
        self.iter().find(|row| row.id == id)
    }

    /// A source without an enabled intake can still be tested in settings.
    pub fn discovers(&self, source: &ProjectSourceId, kind: WorkKind) -> bool {
        self.iter()
            .any(|row| row.enabled && &row.source_id == source && row.kind == kind)
    }

    /// Common conditions explain why no intake matched an item.
    pub fn common_filters(
        &self,
        source: &ProjectSourceId,
        kind: WorkKind,
    ) -> Vec<IssueFilterClause> {
        let mut rows = self
            .iter()
            .filter(|row| row.enabled && &row.source_id == source && row.kind == kind);
        let Some(first) = rows.next() else {
            return Vec::new();
        };
        let mut filters = first.filters.clone();
        for row in rows {
            filters.retain(|filter| row.filters.contains(filter));
        }
        filters
    }

    /// First eligible match in settings order. Suspension pauses starts only.
    /// Without a source result, clauses that cannot be evaluated locally fail closed.
    pub fn route(&self, source: &ProjectSourceId, issue: &Issue) -> Option<IntakeRoute<'_>> {
        self.route_with(source, issue, |_| true, |_, _| false)
    }

    /// Apply additional eligibility (such as completion history) before testing
    /// filters. Only clauses without a local answer need a source result.
    pub fn route_with(
        &self,
        source: &ProjectSourceId,
        issue: &Issue,
        mut eligible: impl FnMut(&ProjectIntake) -> bool,
        mut source_matches: impl FnMut(IntakeId, &IssueFilterClause) -> bool,
    ) -> Option<IntakeRoute<'_>> {
        let done = issue.is_completed()
            || issue
                .tracker_state
                .as_ref()
                .is_some_and(|state| state.is_final);
        let winner = self.iter().find(|row| {
            row.enabled
                && &row.source_id == source
                && row.kind == issue.work_kind()
                && (!done || row.accept_done)
                && eligible(row)
                && row.matches_filters(issue, &mut source_matches)
        })?;
        let intake_id = winner.id;
        Some(match winner.assigned_workflow() {
            None => IntakeRoute::Unassigned { intake_id },
            Some(workflow_name) => IntakeRoute::Assigned {
                intake_id,
                workflow_name,
            },
        })
    }

    fn index(&self, id: IntakeId) -> Result<usize, IntakeError> {
        self.iter()
            .position(|row| row.id == id)
            .ok_or(IntakeError::UnknownId(id))
    }

    /// An editor snapshot can predate a run ending or an explicit resume.
    pub fn preserve_failure_state(&mut self, saved: &Self) {
        for row in &mut self.0 {
            let current = saved.get(row.id);
            row.failure_streak = current.map_or(0, |row| row.failure_streak);
            row.suspended = current.is_some_and(|row| row.suspended);
        }
    }

    /// Check a draft name against the same rules as a saved intake.
    pub fn validate_name(&self, id: IntakeId, name: &str) -> Result<(), IntakeError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(IntakeError::BlankName);
        }
        let folded = name.to_lowercase();
        if self
            .iter()
            .any(|other| other.id != id && other.name.to_lowercase() == folded)
        {
            return Err(IntakeError::DuplicateName(name.to_owned()));
        }
        Ok(())
    }

    fn validate(&self, row: &mut ProjectIntake) -> Result<(), IntakeError> {
        self.validate_name(row.id, &row.name)?;
        row.name = row.name.trim().to_owned();
        if row.source_id.as_str().trim().is_empty() {
            return Err(IntakeError::BlankSource);
        }
        if row.checkout_retries > 5 {
            return Err(IntakeError::InvalidRetries);
        }
        if !(10..=60).contains(&row.checkout_retry_delay_seconds) {
            return Err(IntakeError::InvalidRetryDelay);
        }
        Ok(())
    }

    pub fn add(&mut self, mut row: ProjectIntake) -> Result<(), IntakeError> {
        if self.get(row.id).is_some() {
            return Err(IntakeError::DuplicateId(row.id));
        }
        self.validate(&mut row)?;
        row.update_completion_cutoff(None);
        self.0.push(row);
        Ok(())
    }

    /// A rejected edit leaves the original row intact.
    pub fn edit(
        &mut self,
        id: IntakeId,
        edit: impl FnOnce(&mut ProjectIntake),
    ) -> Result<(), IntakeError> {
        let index = self.index(id)?;
        let mut row = self.0[index].clone();
        edit(&mut row);
        row.id = id;
        self.validate(&mut row)?;
        row.update_completion_cutoff(Some(&self.0[index]));
        self.0[index] = row;
        Ok(())
    }

    /// Move to a zero-based position, appending for positions past the end.
    pub fn move_to(&mut self, id: IntakeId, position: usize) -> Result<(), IntakeError> {
        let index = self.index(id)?;
        let row = self.0.remove(index);
        self.0.insert(position.min(self.0.len()), row);
        Ok(())
    }

    pub fn remove_for_source(&mut self, source_id: &ProjectSourceId) {
        self.0.retain(|row| &row.source_id != source_id);
    }

    pub fn remove(&mut self, id: IntakeId) -> Result<ProjectIntake, IntakeError> {
        let index = self.index(id)?;
        Ok(self.0.remove(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intake(name: &str) -> ProjectIntake {
        ProjectIntake::new(name, ProjectSourceId::new("repo"), WorkKind::PullRequest)
    }

    #[test]
    fn partial_discovery_looks_up_only_keys_missing_after_provider_searches() {
        let mut row = ProjectIntake::new("Team", ProjectSourceId::new("repo"), WorkKind::Issue);
        row.filters
            .push(IssueFilterClause::raw("team", "eng", false));
        let mut calls = Vec::new();
        let listing =
            IntakeListing::read_with_known(
                std::slice::from_ref(&row),
                |filters| {
                    if filters.is_empty() {
                        Ok(IssueList::new("repo", vec![Issue::new(1, "Base", "")])
                            .with_complete(false))
                    } else {
                        Ok(IssueList::new("repo", vec![Issue::new(2, "Search", "")])
                            .with_server_filtered(true))
                    }
                },
                1..=3,
                |number| {
                    calls.push(number);
                    Some(Issue::new(number, "Lookup", ""))
                },
            )
            .unwrap();
        assert_eq!(calls, [3]);
        assert_eq!(listing.list.issues.len(), 3);
        assert!(listing.matches.contains(row.id, 2));
        assert!(!listing.matches.contains(row.id, 3));
    }

    #[test]
    fn routing_checks_source_kind_enabled_and_every_clause_before_an_empty_fallback() {
        let source = ProjectSourceId::new("repo");
        let issue_row = |name| ProjectIntake::new(name, source.clone(), WorkKind::Issue);
        let mut disabled = issue_row("Disabled");
        disabled.enabled = false;
        let mut other = issue_row("Other");
        other.source_id = ProjectSourceId::new("other");
        let mut bugs = issue_row("Bugs");
        bugs.suspended = true;
        bugs.filters = vec![
            IssueFilterClause::label("bug"),
            IssueFilterClause::label("ready"),
        ];
        let fallback = issue_row("Everything");
        let mut rows =
            ProjectIntakes::try_from(vec![disabled, other, intake("PRs"), bugs.clone()]).unwrap();
        let mut issue = Issue::new(1, "Bug", "");
        issue.labels.push("bug".into());
        assert_eq!(rows.route(&source, &issue), None);
        rows.add(fallback.clone()).unwrap();
        assert_eq!(
            rows.route(&source, &issue),
            Some(IntakeRoute::Unassigned {
                intake_id: fallback.id
            })
        );
        issue.labels.push("READY".into());
        assert_eq!(
            rows.route(&source, &issue),
            Some(IntakeRoute::Unassigned { intake_id: bugs.id })
        );
    }

    #[test]
    fn completion_cutoff_survives_edits_and_reload_until_disabled() {
        let mut row = intake("Post-merge");
        let id = row.id;
        row.accept_done = true;
        row.accept_done_since_ms = Some(100);
        let mut rows = ProjectIntakes::try_from(vec![row]).unwrap();
        rows.edit(id, |row| row.name = "Review".into()).unwrap();
        let row = rows.get(id).unwrap();
        assert!(!row.accepts_completion(None));
        assert!(!row.accepts_completion(Some(99)));
        assert!(row.accepts_completion(Some(100)));
        rows.edit(id, |row| row.include_already_completed = true)
            .unwrap();
        let mut saved: ProjectIntakes =
            serde_json::from_str(&serde_json::to_string(&rows).unwrap()).unwrap();
        assert_eq!(rows, saved);
        assert!(saved.get(id).unwrap().accepts_completion(None));
        saved.edit(id, |row| row.enabled = false).unwrap();
        assert_eq!(saved.get(id).unwrap().accept_done_since_ms, None);
        saved.edit(id, |row| row.enabled = true).unwrap();
        assert!(saved.get(id).unwrap().accept_done_since_ms.unwrap() > 100);
        saved.edit(id, |row| row.accept_done = false).unwrap();
        assert!(!saved.get(id).unwrap().accepts_completion(Some(100)));
    }

    #[test]
    fn done_and_history_checks_precede_source_filters() {
        use factory_module_api::issues::TrackerState;
        let source = ProjectSourceId::new("repo");
        let candidate = |name, accept_done| {
            let mut row = ProjectIntake::new(name, source.clone(), WorkKind::Issue);
            row.accept_done = accept_done;
            row.filters
                .push(IssueFilterClause::raw("team", "backend", false));
            row
        };
        let history = candidate("New completions", true);
        let winner = candidate("All completions", true);
        let rows = ProjectIntakes::try_from(vec![
            candidate("Open", false),
            history.clone(),
            winner.clone(),
        ])
        .unwrap();
        let mut closed = Issue::new(1, "Closed", "");
        closed.tracker_state = Some(TrackerState::new("closed", "Closed", true));
        let mut completed = Issue::new(2, "Completed", "");
        completed.completed_at = Some("2026-12-05".into());
        for issue in [closed, completed] {
            assert_eq!(rows.route(&source, &issue), None);
            let route = rows.route_with(
                &source,
                &issue,
                |row| row.id != history.id,
                |id, clause| {
                    assert_eq!(id, winner.id);
                    clause == &winner.filters[0]
                },
            );
            assert_eq!(
                route,
                Some(IntakeRoute::Unassigned {
                    intake_id: winner.id
                })
            );
        }
    }

    #[test]
    fn intake_account_choices_follow_ids_through_edits_and_reload() {
        let first = intake("Review");
        let mut second = intake("Fix issue");
        second.kind = WorkKind::Issue;
        let mut rows = ProjectIntakes::try_from(vec![first.clone(), second.clone()]).unwrap();
        for (row, account) in [(&first, "personal"), (&second, "work")] {
            rows.edit(row.id, |draft| {
                draft
                    .accounts
                    .insert(crate::default_provider(), account.into());
            })
            .unwrap();
            assert_eq!(rows.get(row.id).unwrap().for_routing(), *row);
        }
        rows.move_to(second.id, 0).unwrap();
        let saved: ProjectIntakes =
            serde_json::from_str(&serde_json::to_string(&rows).unwrap()).unwrap();
        assert_eq!(
            saved.get(first.id).unwrap().accounts[&crate::default_provider()],
            "personal"
        );
        assert_eq!(
            saved.get(second.id).unwrap().accounts[&crate::default_provider()],
            "work"
        );
        assert_eq!(saved.iter().next().unwrap().id, second.id);
    }

    #[test]
    fn new_intakes_have_safe_defaults() {
        let row = intake("Review");
        assert!(row.enabled);
        assert!(row.filters.is_empty());
        assert_eq!(row.workflow_name, None);
        assert!(!row.accept_done);
        assert!(!row.include_already_completed);
        assert_eq!(row.checkout_retries, 3);
        assert_eq!(row.checkout_retry_delay_seconds, 10);
        assert_eq!(row.failure_streak, 0);
        assert!(!row.suspended);
    }

    #[test]
    fn rejects_duplicate_names_and_ids_on_insert_edit_and_load() {
        let mut rows = ProjectIntakes::default();
        let first = intake("Review");
        let second = intake("Triage");
        let duplicate = intake(" rEVieW ");
        rows.add(first.clone()).unwrap();
        let error = Err(IntakeError::DuplicateName("rEVieW".into()));
        assert_eq!(rows.add(duplicate.clone()), error);
        assert_eq!(
            rows.add(first.clone()),
            Err(IntakeError::DuplicateId(first.id))
        );
        for invalid in [&first, &duplicate] {
            let saved = serde_json::json!([first, invalid]);
            assert!(serde_json::from_value::<ProjectIntakes>(saved).is_err());
        }
        rows.add(second.clone()).unwrap();
        assert_eq!(rows.edit(second.id, |row| row.name = duplicate.name), error);
        assert_eq!(rows.get(second.id), Some(&second));
        rows.edit(second.id, |row| {
            row.id = first.id;
            row.name = "TRIAGE".into();
        })
        .unwrap();
        assert_eq!(rows.get(second.id).unwrap().name, "TRIAGE");
    }

    #[test]
    fn checkout_bounds_apply_on_add_edit_and_load() {
        for (retries, delay, expected) in [
            (0, 10, Ok(())),
            (5, 60, Ok(())),
            (6, 10, Err(IntakeError::InvalidRetries)),
            (3, 9, Err(IntakeError::InvalidRetryDelay)),
            (3, 61, Err(IntakeError::InvalidRetryDelay)),
        ] {
            let mut row = intake("Review");
            let mut rows = ProjectIntakes::default();
            rows.add(row.clone()).unwrap();
            row.checkout_retries = retries;
            row.checkout_retry_delay_seconds = delay;
            assert_eq!(rows.edit(row.id, |draft| *draft = row.clone()), expected);
            let saved = serde_json::json!([row]);
            assert_eq!(
                serde_json::from_value::<ProjectIntakes>(saved).is_ok(),
                expected.is_ok()
            );
            assert_eq!(ProjectIntakes::default().add(row), expected);
        }
    }
}
