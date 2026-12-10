//! Creating a new local repository and registering it as a project.

use factory_config::{
    InitRepositoryOptions, display_with_tilde, init_local_repository, project_dir_name,
    resolve_new_repository_destination, validate_branch_name,
};
use factory_types::expand_tilde;
use nsh_core::prelude::*;

use crate::jobs::{flatten_worker_result, run_in_background};
use crate::projects::{project_forms, register_project_with_branch};
use crate::shell::shell;
use crate::state::core;

pub fn create_name_input() -> String {
    project_forms().with(|s| s.create_name_input.clone())
}

pub fn set_create_name_input(value: &str) {
    project_forms().update(|s| s.create_name_input = value.to_owned());
}

pub fn create_location_input() -> String {
    project_forms().with(|s| s.create_location_input.clone())
}

pub fn set_create_location_input(value: &str) {
    project_forms().update(|s| s.create_location_input = value.to_owned());
}

pub fn create_branch_input() -> String {
    project_forms().with(|s| s.create_branch_input.clone())
}

pub fn set_create_branch_input(value: &str) {
    project_forms().update(|s| s.create_branch_input = value.to_owned());
}

pub fn create_readme() -> bool {
    project_forms().with(|s| s.create_readme)
}

pub fn toggle_create_readme() {
    project_forms().update(|s| s.create_readme = !s.create_readme);
}

pub fn create_in_progress() -> bool {
    project_forms().with(|s| s.create_in_progress)
}

/// Directory to open the folder picker at when choosing where to create a new local repository.
pub fn create_browse_start_dir() -> Option<std::path::PathBuf> {
    core().with_untracked(|core| {
        project_forms().with_untracked(|forms| {
            let location = forms.create_location_input.trim();
            if !location.is_empty() {
                let expanded = expand_tilde(location);
                if expanded.is_dir() {
                    return Some(expanded);
                }
            }
            core.projects_dir().filter(|dir| dir.is_dir())
        })
    })
}

pub fn create_destination_caption() -> String {
    core().with(|core| {
        project_forms().with(|forms| {
            let location = forms.create_location_input.trim();
            let parent = if location.is_empty() {
                let Some(projects_dir) = core.home.as_ref().and(core.projects_dir()) else {
                    return "The Bruk folder is not available.".to_owned();
                };
                projects_dir
            } else {
                let expanded = expand_tilde(location);
                if !expanded.is_absolute() {
                    return "Enter an absolute folder path, or leave blank for the default folder."
                        .to_owned();
                }
                expanded
            };
            let name = forms.create_name_input.trim();
            if name.is_empty() {
                format!("Creates in {}/", display_with_tilde(&parent))
            } else {
                format!(
                    "Creates {}",
                    display_with_tilde(&parent.join(project_dir_name(name)))
                )
            }
        })
    })
}

/// Creates and initializes a new local git repository on a background thread, then registers
/// it as a project with the initialized default branch.
pub fn create_local_repository_project() {
    let mut job = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_forms().update(|forms| {
                    if forms.create_in_progress {
                        return;
                    }
                    let name = forms.create_name_input.trim().to_owned();
                    if name.is_empty() {
                        forms.registration_error = Some("enter a project name".to_owned());
                        return;
                    }
                    // Checked before creating, so a taken name doesn't leave a repository no project uses.
                    if let Err(message) = core.check_new_project_name(&name) {
                        forms.registration_error = Some(message);
                        return;
                    }
                    let default_projects_dir = match core.home.as_ref().and(core.projects_dir()) {
                        Some(dir) => dir,
                        None if !forms.create_location_input.trim().is_empty() => {
                            std::path::PathBuf::new()
                        }
                        None => {
                            forms.registration_error =
                                Some("The Bruk folder is not available.".to_owned());
                            return;
                        }
                    };
                    let destination = match resolve_new_repository_destination(
                        &forms.create_location_input,
                        &default_projects_dir,
                        &name,
                    ) {
                        Ok(destination) => destination,
                        Err(err) => {
                            forms.registration_error = Some(err.to_string());
                            return;
                        }
                    };
                    let default_branch = match validate_branch_name(&forms.create_branch_input) {
                        Ok(branch) => branch,
                        Err(err) => {
                            forms.registration_error = Some(err.to_string());
                            return;
                        }
                    };
                    if !core.using_sample_projects
                        && core
                            .factory
                            .projects()
                            .iter()
                            .any(|project| project.root_path == destination)
                    {
                        forms.registration_error = Some(format!(
                            "A project is already registered at '{}'.",
                            destination.display()
                        ));
                        return;
                    }
                    let options = InitRepositoryOptions {
                        default_branch,
                        create_readme: forms.create_readme,
                        project_name: name.clone(),
                        initial_commit: true,
                    };
                    forms.create_in_progress = true;
                    forms.registration_error = None;
                    shell.status_message = Some(format!(
                        "Creating repository at {}…",
                        display_with_tilde(&destination)
                    ));
                    job = Some((name, destination, options));
                })
            })
        })
    });

    let Some((name, destination, options)) = job else {
        return;
    };
    run_in_background(
        "creating a project's repository",
        move || init_local_repository(&destination, &options),
        move |result| {
            let result = flatten_worker_result(result);
            project_forms().update(|s| s.create_in_progress = false);
            match result {
                Ok(initialized) => {
                    let path = initialized.path.display().to_string();
                    if register_project_with_branch(&name, &path, &initialized.default_branch) {
                        project_forms().update(|s| {
                            s.create_name_input.clear();
                            s.create_location_input.clear();
                            s.create_branch_input = "main".to_owned();
                            s.create_readme = true;
                        });
                    }
                }
                Err(message) => batch(|| {
                    shell().update(|shell| {
                        project_forms().update(|forms| {
                            forms.registration_error = Some(message.clone());
                            shell.status_message = Some(message);
                        })
                    })
                }),
            }
        },
    );
}
