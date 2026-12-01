//! The Bruk folder: first-launch setup of where it lives, and the paths in it.

use std::sync::Arc;

use factory_config::{BrukHome, HomeEnvironment, display_with_tilde};
use factory_storage::ProjectDatabase;
use factory_types::{ProjectId, expand_tilde};

use crate::secrets::secrets;
use crate::shell::shell;
use crate::state::{AppState, core, install_state};

/// First-launch choice of where the Bruk folder lives.
#[derive(Clone)]
pub(crate) struct HomeSetupDraft {
    pub(crate) environment: HomeEnvironment,
    pub(crate) root_input: String,
    pub(crate) legacy_database: Option<std::path::PathBuf>,
    pub(crate) import_legacy: bool,
    pub(crate) error: Option<String>,
}

pub fn needs_home_setup() -> bool {
    shell().with(|s| s.home_setup.is_some())
}

pub fn home_setup_root_input() -> String {
    shell().with(|s| {
        s.home_setup
            .as_ref()
            .map(|d| d.root_input.clone())
            .unwrap_or_default()
    })
}

pub fn set_home_setup_root_input(value: &str) {
    shell().update(|s| {
        if let Some(draft) = s.home_setup.as_mut() {
            draft.root_input = value.to_owned();
            draft.error = None;
        }
    });
}

/// Whether the folder typed in setup already holds a Bruk database (it will be reused as-is).
pub fn home_setup_target_has_database() -> bool {
    shell().with(|s| {
        s.home_setup.as_ref().is_some_and(|d| {
            let trimmed = d.root_input.trim();
            !trimmed.is_empty() && BrukHome::at(expand_tilde(trimmed)).is_initialized()
        })
    })
}

pub fn home_setup_legacy_database() -> Option<String> {
    shell().with(|s| {
        s.home_setup
            .as_ref()
            .and_then(|d| d.legacy_database.as_deref())
            .map(display_with_tilde)
    })
}

pub fn home_setup_import_legacy() -> bool {
    shell().with(|s| s.home_setup.as_ref().is_some_and(|d| d.import_legacy))
}

pub fn toggle_home_setup_import_legacy() {
    shell().update(|s| {
        if let Some(draft) = s.home_setup.as_mut() {
            draft.import_legacy = !draft.import_legacy;
        }
    });
}

pub fn home_setup_error() -> Option<String> {
    shell().with(|s| s.home_setup.as_ref().and_then(|d| d.error.clone()))
}

/// Creates (or adopts) the chosen Bruk folder, then loads the app from it.
pub fn complete_home_setup() {
    let Some((draft, path_lookup, secret_store)) = core().with_untracked(|core| {
        shell().with_untracked(|shell| {
            secrets().with_untracked(|secrets| {
                shell.home_setup.clone().map(|draft| {
                    (
                        draft,
                        core.path_lookup.clone(),
                        Arc::clone(&secrets.secret_store),
                    )
                })
            })
        })
    }) else {
        return;
    };
    let legacy_paths = draft.environment.legacy_database_paths.clone();
    match draft.environment.set_up_with_importer(
        &draft.root_input,
        draft.import_legacy,
        ProjectDatabase::copy_database,
    ) {
        Ok(setup) => {
            let root_display = display_with_tilde(setup.home.root());
            log::info!(
                target: "bruk::app",
                "home_setup.completed root={root_display} adopted_existing={} imported_legacy={}",
                setup.adopted_existing,
                setup.imported_from.is_some()
            );
            let mut loaded =
                AppState::from_home(setup.home, path_lookup, secret_store, legacy_paths);
            if loaded.shell.status_message.is_none() {
                loaded.shell.status_message = Some(
                    match (&setup.imported_from, setup.adopted_existing) {
                        (Some(legacy), _) => format!(
                            "Bruk folder ready at {root_display} · imported projects and preferences from {}",
                            display_with_tilde(legacy)
                        ),
                        (None, true) => format!("Using existing Bruk folder at {root_display}"),
                        (None, false) => format!("Bruk folder ready at {root_display}"),
                    },
                );
            }
            install_state(loaded);
        }
        Err(err) => {
            log::warn!(target: "bruk::app", "home_setup.failed err={err}");
            shell().update(|s| {
                if let Some(draft) = s.home_setup.as_mut() {
                    draft.error = Some(err.to_string());
                }
            });
        }
    }
}

/// Paths inside the active Bruk folder: (folder, database, cloned projects, run workspaces).
pub fn home_paths_display() -> Option<(String, String, String, String)> {
    core().with(|s| {
        s.home.as_ref().map(|home| {
            (
                display_with_tilde(home.root()),
                display_with_tilde(home.database_path()),
                display_with_tilde(&home.projects_dir()),
                display_with_tilde(&home.runs_dir()),
            )
        })
    })
}

pub fn home_root() -> Option<std::path::PathBuf> {
    core().with_untracked(|s| s.home.as_ref().map(|home| home.root().to_path_buf()))
}

pub fn home_root_display() -> String {
    core().with(|s| {
        s.home
            .as_ref()
            .map(|home| display_with_tilde(home.root()))
            .unwrap_or_else(|| "Unavailable".to_owned())
    })
}

/// Whether a project's clone lives in the Bruk folder (as opposed to an external clone).
pub fn project_is_managed(id: ProjectId) -> bool {
    core().with(|s| {
        let Some(home) = s.home.as_ref() else {
            return false;
        };
        s.factory
            .project(id)
            .is_some_and(|project| home.is_managed_project(&project.root_path))
    })
}

pub fn db_path_display() -> String {
    core().with(|s| s.db_path_display.clone())
}
