//! Cloning a repository into the Bruk folder and registering it as a project.

use factory_config::{clone_repository, display_with_tilde, parse_clone_source, project_dir_name};
use nsh_core::prelude::*;

use crate::jobs::{flatten_worker_result, run_in_background};
use crate::projects::{project_forms, register_project_with_branch};
use crate::shell::shell;
use crate::state::core;

pub fn clone_source_input() -> String {
    project_forms().with(|s| s.clone_source_input.clone())
}

fn suggested_clone_name(source: &str) -> String {
    parse_clone_source(source)
        .map(|parsed| parsed.suggested_name)
        .unwrap_or_default()
}

/// Updates the repository field, keeping the project name in step with it until the user
/// types a name of their own.
pub fn set_clone_source_input(value: &str) {
    project_forms().update(|s| {
        let name_follows_source = s.clone_name_input.trim().is_empty()
            || s.clone_name_input == suggested_clone_name(&s.clone_source_input);
        s.clone_source_input = value.to_owned();
        if name_follows_source {
            s.clone_name_input = suggested_clone_name(value);
        }
    });
}

pub fn clone_name_input() -> String {
    project_forms().with(|s| s.clone_name_input.clone())
}

pub fn set_clone_name_input(value: &str) {
    project_forms().update(|s| s.clone_name_input = value.to_owned());
}

pub fn clone_in_progress() -> bool {
    project_forms().with(|s| s.clone_in_progress)
}

pub fn clone_destination_caption() -> String {
    core().with(|core| {
        project_forms().with(|forms| {
            let Some(projects_dir) = core.home.as_ref().and(core.projects_dir()) else {
                return "The Bruk folder is not available.".to_owned();
            };
            let name = forms.clone_name_input.trim();
            if name.is_empty() {
                format!("Clones into {}/", display_with_tilde(&projects_dir))
            } else {
                format!(
                    "Clones into {}",
                    display_with_tilde(&projects_dir.join(project_dir_name(name)))
                )
            }
        })
    })
}

/// Clones the repository typed in the Clone form into the default projects directory
/// (`<Bruk folder>/projects` unless changed in Preferences) on a background thread, then
/// registers it with the branch the clone checked out.
pub fn clone_and_register_project() {
    let mut job = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_forms().update(|forms| {
                    if forms.clone_in_progress {
                        return;
                    }
                    let Some(home) = core.home.clone() else {
                        forms.registration_error =
                            Some("The Bruk folder is not available.".to_owned());
                        return;
                    };
                    let source = match parse_clone_source(&forms.clone_source_input) {
                        Ok(source) => source,
                        Err(err) => {
                            forms.registration_error = Some(err.to_string());
                            return;
                        }
                    };
                    let name = match forms.clone_name_input.trim() {
                        "" => source.suggested_name.clone(),
                        typed => typed.to_owned(),
                    };
                    // Checked before cloning, so a taken name doesn't leave a clone no project uses.
                    if let Err(message) = core.check_new_project_name(&name) {
                        forms.registration_error = Some(message);
                        return;
                    }
                    let destination = core
                        .preferences
                        .general
                        .projects_dir(&home)
                        .join(project_dir_name(&name));
                    if let Err(message) = core.check_project_path(&destination) {
                        forms.registration_error = Some(message);
                        return;
                    }
                    forms.clone_in_progress = true;
                    forms.registration_error = None;
                    shell.status_message = Some(format!(
                        "Cloning {} into {}…",
                        source.url,
                        display_with_tilde(&destination)
                    ));
                    job = Some((name, source.url, destination));
                })
            })
        })
    });

    let Some((name, url, destination)) = job else {
        return;
    };
    run_in_background(
        "cloning a project",
        move || clone_repository(&url, &destination),
        move |result| {
            let result = flatten_worker_result(result);
            project_forms().update(|s| s.clone_in_progress = false);
            match result {
                Ok(cloned) => {
                    let path = cloned.path.display().to_string();
                    if register_project_with_branch(&name, &path, &cloned.default_branch) {
                        project_forms().update(|s| {
                            s.clone_source_input.clear();
                            s.clone_name_input.clear();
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
