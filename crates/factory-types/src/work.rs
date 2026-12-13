//! Stable identities for tracker work within one project.

pub use factory_module_api::issues::{WorkKind, WorkTarget};
use serde::{Deserialize, Serialize};

/// The project's stable name for a configured source. It may initially be
/// copied from the module source ID, but only project settings map it back.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectSourceId(String);

impl ProjectSourceId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Identifies a tracker item within a project, independent of its display key
/// (such as MKT-12). Cross-project indexes must also include the project ID.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkKey {
    pub source_id: ProjectSourceId,
    pub kind: WorkKind,
    pub number: u32,
}

impl WorkKey {
    /// The work a run belongs to, even after its source stops listing it.
    pub fn label(&self) -> String {
        match self.kind {
            WorkKind::Issue => format!("Issue #{}", self.number),
            WorkKind::PullRequest => format!("Pull request #{}", self.number),
        }
    }

    /// The provider-local address after resolving this key's source.
    pub fn target(&self) -> WorkTarget {
        WorkTarget {
            kind: self.kind,
            number: self.number,
        }
    }

    pub fn new(source_id: ProjectSourceId, kind: WorkKind, number: u32) -> Self {
        Self {
            source_id,
            kind,
            number,
        }
    }
}

// Encode as a string so snapshots and other JSON maps can use the same
// identity as their keys. Parse from the right to leave source IDs opaque.
impl Serialize for WorkKey {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&format_args!(
            "{}:{}:{}",
            self.source_id.as_str(),
            self.kind.as_str(),
            self.number
        ))
    }
}

impl<'de> Deserialize<'de> for WorkKey {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let saved = String::deserialize(deserializer)?;
        let (prefix, number) = saved
            .rsplit_once(':')
            .ok_or_else(|| D::Error::custom("missing work number"))?;
        let (source, kind) = prefix
            .rsplit_once(':')
            .ok_or_else(|| D::Error::custom("missing work kind"))?;
        Ok(Self::new(
            ProjectSourceId::new(source),
            kind.parse().map_err(D::Error::custom)?,
            number.parse().map_err(D::Error::custom)?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn work_keys_distinguish_source_kind_and_number() {
        let repo = ProjectSourceId::new("team:repo");
        let first = WorkKey::new(repo.clone(), WorkKind::Issue, 12);
        let items = HashMap::from([
            (first.clone(), 1),
            (
                WorkKey::new(ProjectSourceId::new("itsaplan"), WorkKind::Issue, 12),
                2,
            ),
            (WorkKey::new(repo.clone(), WorkKind::PullRequest, 12), 3),
            (WorkKey::new(repo.clone(), WorkKind::Issue, 13), 4),
        ]);
        assert_eq!(items.len(), 4);
        assert_eq!(items[&WorkKey::new(repo, WorkKind::Issue, 12)], 1);
        let saved = serde_json::to_value(&items).unwrap();
        assert_eq!(saved["team:repo:pull_request:12"], 3);
        assert_eq!(
            serde_json::from_value::<HashMap<WorkKey, i32>>(saved).unwrap(),
            items
        );
        let encoded = serde_json::to_string(&first).unwrap();
        assert_eq!(serde_json::from_str::<WorkKey>(&encoded).unwrap(), first);
    }

    #[test]
    fn malformed_work_keys_are_not_guessed() {
        for value in ["12", "github:12", "team:other:12", "team:issue:-1"] {
            assert!(serde_json::from_value::<WorkKey>(value.into()).is_err());
        }
    }
}
