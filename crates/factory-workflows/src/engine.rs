use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_types::model::{Project, ProjectId};

/// Errors returned by [`FactoryState`] operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FactoryError {
    #[error("project name cannot be empty")]
    EmptyProjectName,
    #[error("project path cannot be empty")]
    EmptyProjectPath,
}

/// In-memory registry of the projects Bruk has registered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactoryState {
    projects: Vec<Project>,
    next_project_id: ProjectId,
}

impl Default for FactoryState {
    fn default() -> Self {
        Self::with_starter_catalog()
    }
}

impl FactoryState {
    /// Creates an empty factory with no projects.
    pub fn empty() -> Self {
        Self {
            projects: Vec::new(),
            next_project_id: 1,
        }
    }

    /// Creates a factory with a pre-loaded list of persisted projects.
    pub fn with_projects(projects: Vec<Project>) -> Self {
        let mut state = Self::empty();
        let next_id = projects.iter().map(|project| project.id).max().unwrap_or(0) + 1;
        state.projects = projects;
        state.next_project_id = next_id;
        state
    }

    /// Creates a factory pre-populated with a sample project.
    pub fn with_starter_catalog() -> Self {
        let mut state = Self::empty();

        let _ = state.add_project(
            "software-factory",
            PathBuf::from("."),
            "main",
            "Rust + Native Shell macOS desktop workspace",
        );
        state
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.projects.iter().find(|project| project.id == id)
    }

    /// Registers a new project workspace.
    pub fn add_project(
        &mut self,
        name: impl Into<String>,
        root_path: impl Into<PathBuf>,
        default_branch: impl Into<String>,
        description: impl Into<String>,
    ) -> Result<&Project, FactoryError> {
        let name = name.into().trim().to_owned();
        if name.is_empty() {
            return Err(FactoryError::EmptyProjectName);
        }

        let root_path = root_path.into();
        if root_path.as_os_str().is_empty() {
            return Err(FactoryError::EmptyProjectPath);
        }

        let branch = default_branch.into().trim().to_owned();
        let default_branch = if branch.is_empty() {
            "main".to_owned()
        } else {
            branch
        };

        let id = self.next_project_id;
        self.next_project_id += 1;

        self.projects.push(Project {
            id,
            name,
            root_path,
            default_branch,
            description: description.into().trim().to_owned(),
        });

        Ok(self.projects.last().expect("project just pushed"))
    }

    /// Inserts an already-persisted project (for syncing with SQLite).
    pub fn insert_project(&mut self, project: Project) {
        if project.id >= self.next_project_id {
            self.next_project_id = project.id + 1;
        }
        self.projects.push(project);
    }

    /// Removes a project by id. Returns `true` if removed.
    pub fn remove_project(&mut self, id: ProjectId) -> bool {
        let before = self.projects.len();
        self.projects.retain(|project| project.id != id);
        self.projects.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_project_and_rejects_empty_fields() {
        let mut state = FactoryState::empty();
        assert_eq!(
            state.add_project("  ", "/tmp/demo", "main", ""),
            Err(FactoryError::EmptyProjectName)
        );
        assert_eq!(
            state.add_project("demo", "", "main", ""),
            Err(FactoryError::EmptyProjectPath)
        );

        let project = state
            .add_project("demo", "/tmp/demo", "", "Sample repo")
            .unwrap();
        assert_eq!(project.id, 1);
        assert_eq!(project.default_branch, "main");
    }

    #[test]
    fn round_trips_state_via_json() {
        let state = FactoryState::with_starter_catalog();
        let encoded = serde_json::to_string(&state).unwrap();
        let decoded: FactoryState = serde_json::from_str(&encoded).unwrap();
        assert_eq!(state, decoded);
    }
}
