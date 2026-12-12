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
            open_counts: BTreeMap::new(),
            trusted_authors_only: true,
            add_working_label: true,
        }
    }
}

impl SourceSettings {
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
            let synced = match self.last_synced_at {
                Some(ts) => format_synced_relative(ts, now),
                None => self.last_synced_label.clone(),
            };
            let count = self
                .open_counts
                .get(&WorkKind::Issue)
                .copied()
                .unwrap_or_default();
            format!("Connected · {count} open issues · {synced}")
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SourceError {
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
