//! Project-local tracker connections. Module settings remain with the module host,
//! which keys them by project and module source, so each can occur only once.

use std::collections::BTreeMap;

use factory_github::github::{current_unix_seconds, format_synced_relative};
use factory_types::{ProjectSourceId, WorkKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSource {
    pub id: ProjectSourceId,
    pub module_source_id: String,
    #[serde(flatten)]
    pub settings: SourceSettings,
}

impl ProjectSource {
    pub fn new(id: ProjectSourceId, module_source_id: impl Into<String>) -> Self {
        Self {
            id,
            module_source_id: module_source_id.into(),
            settings: SourceSettings::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSettings {
    pub connected: bool,
    pub last_synced_at: Option<i64>,
    pub last_synced_label: String,
    pub last_error: Option<String>,
    completion_states: BTreeMap<WorkKind, CompletionStates>,
    pub open_counts: BTreeMap<WorkKind, u32>,
    pub trusted_authors_only: bool,
    pub add_working_label: bool,
}

impl Default for SourceSettings {
    fn default() -> Self {
        Self {
            connected: false,
            last_synced_at: None,
            last_synced_label: "Never synced".to_owned(),
            last_error: None,
            completion_states: BTreeMap::new(),
            open_counts: BTreeMap::new(),
            trusted_authors_only: true,
            add_working_label: true,
        }
    }
}

/// Save the last known names so a missing state can still be identified in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<String, String>")]
struct CompletionStates(BTreeMap<String, String>);

impl TryFrom<BTreeMap<String, String>> for CompletionStates {
    type Error = SourceError;

    fn try_from(states: BTreeMap<String, String>) -> Result<Self, Self::Error> {
        if states.is_empty() || states.keys().any(|id| id.trim().is_empty()) {
            return Err(SourceError::InvalidCompletionStates);
        }
        Ok(Self(states))
    }
}

impl SourceSettings {
    /// None follows the provider's final states, including newly added ones.
    pub fn completion_states(&self, kind: WorkKind) -> Option<&BTreeMap<String, String>> {
        self.completion_states.get(&kind).map(|states| &states.0)
    }

    pub fn set_completion_states(
        &mut self,
        kind: WorkKind,
        states: BTreeMap<String, String>,
    ) -> Result<(), SourceError> {
        self.completion_states.insert(kind, states.try_into()?);
        Ok(())
    }

    pub fn mark_unverified(&mut self) {
        self.connected = false;
        self.last_error = None;
    }

    pub fn apply_sync_success(&mut self, kind: WorkKind, count: u32, synced_at: i64) {
        self.open_counts.insert(kind, count);
        self.apply_verification_success(synced_at);
    }

    pub fn apply_verification_success(&mut self, synced_at: i64) {
        self.connected = true;
        self.last_error = None;
        self.last_synced_at = Some(synced_at);
        self.last_synced_label = format_synced_relative(synced_at, current_unix_seconds());
    }

    pub fn apply_sync_error(&mut self, error: impl Into<String>) {
        self.connected = false;
        self.last_error = Some(error.into());
    }

    pub fn status_text_at(&self, now: i64) -> String {
        if let Some(err) = self
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("Sync error · {err}")
        } else if !self.connected {
            "Ready to verify · press Test & Sync".to_owned()
        } else {
            format!("Connected · {}", self.sync_summary_at(now))
        }
    }

    /// Last successful counts remain useful when a later attempt fails.
    pub fn sync_summary_at(&self, now: i64) -> String {
        let mut parts = Vec::new();
        for (kind, count) in &self.open_counts {
            let label = match kind {
                WorkKind::Issue => "issues",
                WorkKind::PullRequest => "pull requests",
            };
            parts.push(format!("{count} open {label}"));
        }
        parts.push(match self.last_synced_at {
            Some(ts) => format_synced_relative(ts, now),
            None => self.last_synced_label.clone(),
        });
        parts.join(" · ")
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SourceError {
    #[error("Choose at least one completion state with a nonempty ID.")]
    InvalidCompletionStates,
    #[error("project source and module source IDs cannot be blank")]
    BlankId,
    #[error("project source '{0}' already exists")]
    DuplicateId(String),
    #[error("module source '{0}' already configured for this project")]
    DuplicateModule(String),
}

/// Maintains display order and protects both IDs from edits after insertion.
#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<ProjectSource>")]
pub struct ProjectSources(Vec<ProjectSource>);

impl TryFrom<Vec<ProjectSource>> for ProjectSources {
    type Error = SourceError;

    fn try_from(sources: Vec<ProjectSource>) -> Result<Self, Self::Error> {
        let mut result = Self::default();
        for source in sources {
            result.add(source)?;
        }
        Ok(result)
    }
}

impl ProjectSources {
    pub fn iter(&self) -> impl Iterator<Item = &ProjectSource> {
        self.0.iter()
    }

    pub fn get(&self, id: &ProjectSourceId) -> Option<&ProjectSource> {
        self.iter().find(|source| &source.id == id)
    }

    pub fn by_module(&self, module: &str) -> Option<&ProjectSource> {
        self.iter().find(|source| source.module_source_id == module)
    }

    pub fn settings_mut(&mut self, id: &ProjectSourceId) -> Option<&mut SourceSettings> {
        self.0
            .iter_mut()
            .find(|source| &source.id == id)
            .map(|source| &mut source.settings)
    }

    pub fn mark_unverified(&mut self, module: &str) {
        if let Some(source) = self.0.iter_mut().find(|s| s.module_source_id == module) {
            source.settings.mark_unverified();
        }
    }

    pub fn add(&mut self, source: ProjectSource) -> Result<(), SourceError> {
        if source.id.as_str().trim().is_empty() || source.module_source_id.trim().is_empty() {
            return Err(SourceError::BlankId);
        }
        if self.get(&source.id).is_some() {
            return Err(SourceError::DuplicateId(source.id.as_str().to_owned()));
        }
        if self.by_module(&source.module_source_id).is_some() {
            return Err(SourceError::DuplicateModule(source.module_source_id));
        }
        self.0.push(source);
        Ok(())
    }

    pub fn remove(&mut self, id: &ProjectSourceId) -> Option<ProjectSource> {
        let position = self.0.iter().position(|source| &source.id == id)?;
        Some(self.0.remove(position))
    }

    pub fn first(&self) -> Option<&ProjectSource> {
        self.0.first()
    }

    pub fn first_settings_mut(&mut self) -> Option<&mut SourceSettings> {
        self.0.first_mut().map(|source| &mut source.settings)
    }

    pub(crate) fn github() -> Self {
        let module = factory_types::GITHUB_ISSUE_SOURCE;
        Self(vec![ProjectSource::new(
            ProjectSourceId::new(module),
            module,
        )])
    }

    /// The single-source picker shows the first connection. Selecting a configured
    /// module preserves its project identity and settings.
    pub(crate) fn select(&mut self, module: &str) {
        if let Some(index) = self
            .0
            .iter()
            .position(|source| source.module_source_id == module)
        {
            self.0.swap(0, index);
        } else if !module.trim().is_empty() {
            let mut id = ProjectSourceId::new(module);
            let mut suffix = 1;
            while self.get(&id).is_some() {
                id = ProjectSourceId::new(format!("{module}-{suffix}"));
                suffix += 1;
            }
            self.0.insert(0, ProjectSource::new(id, module));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_summary_keeps_each_last_known_count_after_an_error() {
        let mut settings = SourceSettings::default();
        settings.apply_verification_success(100);
        assert_eq!(settings.status_text_at(110), "Connected · synced just now");
        settings.apply_sync_success(WorkKind::Issue, 3, 110);
        settings.apply_sync_success(WorkKind::PullRequest, 2, 120);
        settings.apply_sync_error("Offline");
        assert_eq!(settings.status_text_at(130), "Sync error · Offline");
        assert_eq!(
            settings.sync_summary_at(130),
            "3 open issues · 2 open pull requests · synced just now"
        );
    }

    #[test]
    fn completion_choices_survive_reload_per_source_and_kind() {
        let mut sources = ProjectSources::github();
        let board = ProjectSourceId::new("board");
        sources
            .add(ProjectSource::new(board.clone(), "itsaplan"))
            .unwrap();
        let repo = sources.first_settings_mut().unwrap();
        assert_eq!(repo.completion_states(WorkKind::Issue), None);
        let issues = BTreeMap::from([("gone".into(), "Old label".into())]);
        let pulls = BTreeMap::from([("merged".into(), "Merged".into())]);
        repo.set_completion_states(WorkKind::Issue, issues.clone())
            .unwrap();
        repo.set_completion_states(WorkKind::PullRequest, pulls.clone())
            .unwrap();
        assert!(
            repo.set_completion_states(WorkKind::Issue, BTreeMap::new())
                .is_err()
        );
        let mut saved = serde_json::to_value(sources).unwrap();
        let loaded: ProjectSources = serde_json::from_value(saved.clone()).unwrap();
        let repo = &loaded.first().unwrap().settings;
        assert_eq!(repo.completion_states(WorkKind::Issue), Some(&issues));
        assert_eq!(repo.completion_states(WorkKind::PullRequest), Some(&pulls));
        assert_eq!(
            loaded
                .get(&board)
                .unwrap()
                .settings
                .completion_states(WorkKind::Issue),
            None
        );
        saved[0]["completion_states"]["issue"] = serde_json::json!({});
        assert!(serde_json::from_value::<ProjectSources>(saved).is_err());
    }

    #[test]
    fn source_identity_is_unique_on_insert_and_load() {
        let repo = ProjectSource::new(ProjectSourceId::new("team"), "github");
        let mut sources = ProjectSources::default();
        sources.add(repo.clone()).unwrap();
        for (id, module, error) in [
            (
                "other",
                "github",
                SourceError::DuplicateModule("github".into()),
            ),
            ("team", "itsaplan", SourceError::DuplicateId("team".into())),
            ("", "itsaplan", SourceError::BlankId),
            ("other", " ", SourceError::BlankId),
        ] {
            let other = ProjectSource::new(ProjectSourceId::new(id), module);
            assert_eq!(sources.add(other.clone()), Err(error));
            let saved = serde_json::json!([repo, other]);
            assert!(serde_json::from_value::<ProjectSources>(saved).is_err());
        }
        assert_eq!(sources.remove(&repo.id), Some(repo));
        assert_eq!(
            serde_json::to_value(&sources).unwrap(),
            serde_json::json!([])
        );
        assert_eq!(
            serde_json::from_str::<ProjectSources>("[]").unwrap(),
            sources
        );
    }
}
