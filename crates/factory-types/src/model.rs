use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Stable identifier for a registered software project.
pub type ProjectId = u64;

/// A target codebase or workspace managed by the software factory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub root_path: PathBuf,
    pub default_branch: String,
    pub description: String,
}
