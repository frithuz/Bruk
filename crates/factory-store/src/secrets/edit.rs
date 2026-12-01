//! Creating, replacing, sharing and deleting secrets.

use std::sync::Arc;

use factory_secrets::{EnvScope, Exposure, InternalPurpose, SecretKind, SecretRecord, Sharing};
use factory_storage::TwoStoreSecrets;
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;
use secrecy::SecretString;

use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::project_settings;
use crate::secrets::keychain::run_keychain_save;
use crate::secrets::secrets;
use crate::state::core;

/// Saves an app secret ("Agent and steps") in the Keychain on a worker thread, then runs
/// `on_saved` once it's saved.
pub fn create_app_keychain_secret(
    name: &str,
    raw_value: &str,
    sharing: Sharing,
    on_saved: impl FnOnce() + 'static,
) {
    let trimmed = name.trim().to_owned();
    let mut job = None;
    core().with_untracked(|core| {
        secrets().update(|secrets| {
            if core.demo_mode {
                secrets.secrets_error =
                    Some("Disable Demo Mode to add real Keychain secrets.".to_owned());
                return;
            }
            let Some(db) = core.db.clone() else {
                secrets.secrets_error = Some("Database unavailable.".to_owned());
                return;
            };
            let record = SecretRecord::new_keychain(
                trimmed.as_str(),
                SecretKind::Env {
                    scope: EnvScope::App {
                        shared_with: sharing,
                    },
                    exposure: Exposure::AgentAndSteps,
                },
                current_unix_seconds(),
            );
            job = Some((db, Arc::clone(&secrets.secret_store), record));
        })
    });
    let Some((db, store, record)) = job else {
        return;
    };
    let secret = SecretString::from(raw_value.to_owned());
    run_keychain_save(
        format!("app-secret:{}", trimmed.to_ascii_lowercase()),
        move || db.create_keychain_secret(store.as_ref(), record, &secret, None),
        move |s, res| match res {
            Ok(saved) => {
                let cleared = s.inbox.inbox.clear_secret_problems(|p| {
                    p.secret_name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&saved.name))
                });
                close_notifications(cleared);
                s.inbox.sync_inbox_selection_and_drafts();
                s.secrets.secrets_error = None;
                s.secrets.secrets_feedback =
                    Some(format!("Saved app secret '{}' in Keychain.", saved.name));
                log::info!(
                    target: "bruk::secrets",
                    "secrets.created id={} name={:?} scope=app source=keychain",
                    saved.id,
                    saved.name
                );
                s.secrets.refresh_secrets_state(s.core);
                true
            }
            Err(err) => {
                log::warn!(
                    target: "bruk::secrets",
                    "secrets.create_failed name={trimmed:?} scope=app source=keychain err={err}"
                );
                s.secrets.secrets_feedback = None;
                s.secrets.secrets_error = Some(err);
                false
            }
        },
        on_saved,
    );
}

/// Saves an app secret ("Agent and steps") that reads its value from a secret manager.
pub fn create_app_manager_secret(
    name: &str,
    manager_id: &str,
    reference: &str,
    sharing: Sharing,
) -> bool {
    let mut ok = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                secrets().update(|secrets| {
                    if core.demo_mode {
                        secrets.secrets_error =
                            Some("Disable Demo Mode to add secret references.".to_owned());
                        return;
                    }
                    let record = SecretRecord::new_manager_ref(
                        name.trim(),
                        SecretKind::Env {
                            scope: EnvScope::App {
                                shared_with: sharing,
                            },
                            exposure: Exposure::AgentAndSteps,
                        },
                        manager_id.trim(),
                        reference.trim(),
                        current_unix_seconds(),
                    );
                    let Some(db_arc) = core.db.as_ref() else {
                        secrets.secrets_error = Some("Database unavailable.".to_owned());
                        return;
                    };
                    let res = db_arc
                        .lock()
                        .ok()
                        .map(|db| db.create_manager_secret(record));
                    match res {
                        Some(Ok(saved)) => {
                            let cleared = inbox.inbox.clear_secret_problems(|p| {
                                p.secret_name
                                    .as_deref()
                                    .is_some_and(|n| n.eq_ignore_ascii_case(&saved.name))
                            });
                            close_notifications(cleared);
                            inbox.sync_inbox_selection_and_drafts();
                            secrets.secrets_error = None;
                            secrets.secrets_feedback =
                                Some(format!("Saved manager secret '{}'.", saved.name));
                            secrets.refresh_secrets_state(core);
                            ok = true;
                        }
                        Some(Err(err)) => {
                            secrets.secrets_feedback = None;
                            secrets.secrets_error = Some(err.to_string());
                        }
                        None => {
                            secrets.secrets_error = Some("Could not lock database.".to_owned());
                        }
                    }
                })
            })
        })
    });
    ok
}

/// Saves a secret ("Agent and steps") of the selected project in the Keychain on a worker
/// thread, then runs `on_saved` once it's saved.
pub fn create_project_keychain_secret(
    name: &str,
    raw_value: &str,
    on_saved: impl FnOnce() + 'static,
) {
    let trimmed = name.trim().to_owned();
    let mut job = None;
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            secrets().with_untracked(|secrets| {
                if core.demo_mode {
                    settings.project_settings_error =
                        Some("Disable Demo Mode to add real Keychain secrets.".to_owned());
                    return;
                }
                let pname = core.selected_project_name();
                let Some(pid) = core.project_id_by_name(&pname) else {
                    settings.project_settings_error =
                        Some("No persisted project selected.".to_owned());
                    return;
                };
                let Some(db) = core.db.clone() else {
                    settings.project_settings_error = Some("Database unavailable.".to_owned());
                    return;
                };
                let record = SecretRecord::new_keychain(
                    trimmed.as_str(),
                    SecretKind::Env {
                        scope: EnvScope::Project(pid),
                        exposure: Exposure::AgentAndSteps,
                    },
                    current_unix_seconds(),
                );
                job = Some((db, Arc::clone(&secrets.secret_store), record, pid, pname));
            })
        })
    });
    let Some((db, store, record, pid, pname)) = job else {
        return;
    };
    let secret = SecretString::from(raw_value.to_owned());
    let label_project = pname.clone();
    run_keychain_save(
        format!("project-secret:{pid}:{}", trimmed.to_ascii_lowercase()),
        move || db.create_keychain_secret(store.as_ref(), record, &secret, Some(&label_project)),
        move |s, res| match res {
            Ok(saved) => {
                let cleared = s.inbox.inbox.clear_secret_problems(|p| {
                    p.secret_name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&saved.name))
                });
                close_notifications(cleared);
                s.inbox.sync_inbox_selection_and_drafts();
                s.settings.project_settings_error = None;
                s.settings.project_settings_feedback =
                    Some(format!("Saved secret '{}' in Keychain.", saved.name));
                log::info!(
                    target: "bruk::secrets",
                    "secrets.created id={} name={:?} scope=project project={pname:?} source=keychain",
                    saved.id,
                    saved.name
                );
                s.secrets.refresh_secrets_state(s.core);
                true
            }
            Err(err) => {
                log::warn!(
                    target: "bruk::secrets",
                    "secrets.create_failed name={trimmed:?} scope=project project={pname:?} source=keychain err={err}"
                );
                s.settings.project_settings_feedback = None;
                s.settings.project_settings_error = Some(err);
                false
            }
        },
        on_saved,
    );
}

/// Saves a secret ("Agent and steps") of the selected project that reads its value from a
/// secret manager.
pub fn create_project_manager_secret(name: &str, manager_id: &str, reference: &str) -> bool {
    let mut ok = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                project_settings().update(|settings| {
                    secrets().update(|secrets| {
                        if core.demo_mode {
                            settings.project_settings_error =
                                Some("Disable Demo Mode to add secret references.".to_owned());
                            return;
                        }
                        let pname = core.selected_project_name();
                        let Some(pid) = core.project_id_by_name(&pname) else {
                            settings.project_settings_error =
                                Some("No persisted project selected.".to_owned());
                            return;
                        };
                        let record = SecretRecord::new_manager_ref(
                            name.trim(),
                            SecretKind::Env {
                                scope: EnvScope::Project(pid),
                                exposure: Exposure::AgentAndSteps,
                            },
                            manager_id.trim(),
                            reference.trim(),
                            current_unix_seconds(),
                        );
                        let Some(db_arc) = core.db.as_ref() else {
                            settings.project_settings_error =
                                Some("Database unavailable.".to_owned());
                            return;
                        };
                        let res = db_arc
                            .lock()
                            .ok()
                            .map(|db| db.create_manager_secret(record));
                        match res {
                            Some(Ok(saved)) => {
                                let cleared = inbox.inbox.clear_secret_problems(|p| {
                                    p.secret_name
                                        .as_deref()
                                        .is_some_and(|n| n.eq_ignore_ascii_case(&saved.name))
                                });
                                close_notifications(cleared);
                                inbox.sync_inbox_selection_and_drafts();
                                settings.project_settings_error = None;
                                settings.project_settings_feedback =
                                    Some(format!("Saved manager secret '{}'.", saved.name));
                                secrets.refresh_secrets_state(core);
                                ok = true;
                            }
                            Some(Err(err)) => {
                                settings.project_settings_feedback = None;
                                settings.project_settings_error = Some(err.to_string());
                            }
                            None => {
                                settings.project_settings_error =
                                    Some("Could not lock database.".to_owned());
                            }
                        }
                    })
                })
            })
        })
    });
    ok
}

/// Saves a named GitHub personal access token in the Keychain on a worker thread, then runs
/// `on_saved` once it's saved.
pub fn create_github_pat_secret(name: &str, raw_token: &str, on_saved: impl FnOnce() + 'static) {
    let trimmed = name.trim().to_owned();
    let mut job = None;
    core().with_untracked(|core| {
        secrets().update(|secrets| {
            if core.demo_mode {
                secrets.secrets_error =
                    Some("Disable Demo Mode to save real GitHub tokens.".to_owned());
                return;
            }
            let Some(db) = core.db.clone() else {
                secrets.secrets_error = Some("Database unavailable.".to_owned());
                return;
            };
            let record = SecretRecord::new_keychain(
                trimmed.as_str(),
                SecretKind::Internal {
                    purpose: InternalPurpose::GitHubPat,
                },
                current_unix_seconds(),
            );
            job = Some((db, Arc::clone(&secrets.secret_store), record));
        })
    });
    let Some((db, store, record)) = job else {
        return;
    };
    let secret = SecretString::from(raw_token.trim().to_owned());
    run_keychain_save(
        format!("github-pat:{}", trimmed.to_ascii_lowercase()),
        move || db.create_keychain_secret(store.as_ref(), record, &secret, None),
        |s, res| match res {
            Ok(saved) => {
                s.secrets.secrets_error = None;
                s.secrets.secrets_feedback =
                    Some(format!("Saved GitHub PAT '{}' in Keychain.", saved.name));
                s.secrets.refresh_secrets_state(s.core);
                true
            }
            Err(err) => {
                s.secrets.secrets_feedback = None;
                s.secrets.secrets_error = Some(err);
                false
            }
        },
        on_saved,
    );
}

/// Replaces a Keychain secret's value on a worker thread, then runs `on_saved` once it's saved.
pub fn replace_secret_value(id: &str, new_value: &str, on_saved: impl FnOnce() + 'static) {
    let id = id.to_owned();
    let mut job = None;
    core().with_untracked(|core| {
        secrets().update(|secrets| {
            if core.demo_mode {
                secrets.secrets_error =
                    Some("Disable Demo Mode to modify Keychain secrets.".to_owned());
                return;
            }
            let Some(db) = core.db.clone() else {
                secrets.secrets_error = Some("Database unavailable.".to_owned());
                return;
            };
            let proj_name = secrets
                .secrets
                .iter()
                .find(|r| r.id == id)
                .and_then(|r| r.project_id())
                .and_then(|pid| core.factory.project(pid))
                .map(|p| p.name.clone());
            job = Some((db, Arc::clone(&secrets.secret_store), proj_name));
        })
    });
    let Some((db, store, proj_name)) = job else {
        return;
    };
    let secret = SecretString::from(new_value.to_owned());
    let save = format!("replace-secret:{id}");
    run_keychain_save(
        save,
        move || db.replace_keychain_secret(store.as_ref(), &id, &secret, proj_name.as_deref()),
        |s, res| match res {
            Ok(saved) => {
                let cleared = s
                    .inbox
                    .inbox
                    .clear_secret_problems(|p| p.secret_id.as_deref() == Some(&saved.id));
                close_notifications(cleared);
                s.inbox.sync_inbox_selection_and_drafts();
                s.secrets.secrets_error = None;
                s.secrets.secrets_feedback = Some(format!("Updated '{}' in Keychain.", saved.name));
                s.settings.project_settings_error = None;
                s.settings.project_settings_feedback =
                    Some(format!("Updated '{}' in Keychain.", saved.name));
                s.secrets.refresh_secrets_state(s.core);
                true
            }
            Err(err) => {
                s.secrets.secrets_feedback = None;
                s.secrets.secrets_error = Some(err.clone());
                s.settings.project_settings_error = Some(err);
                false
            }
        },
        on_saved,
    );
}

/// Switches a secret saved as "MCP servers only" (no longer delivered) to "Agent and steps", so
/// the agent and workflow shell steps get it, and MCP servers' `${VAR}`s with it. Its Keychain
/// item is relabelled on a worker thread.
pub fn switch_secret_to_agent_and_steps(id: &str) {
    let mut job = None;
    core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            if core.demo_mode {
                return;
            }
            let Some(mut record) = secrets.secrets.iter().find(|r| r.id == id).cloned() else {
                return;
            };
            match record.kind {
                SecretKind::Env {
                    exposure: ref mut exp,
                    ..
                } if *exp != Exposure::AgentAndSteps => *exp = Exposure::AgentAndSteps,
                _ => return,
            }
            let proj_name = record
                .project_id()
                .and_then(|pid| core.factory.project(pid))
                .map(|p| p.name.clone());
            job = core
                .db
                .clone()
                .map(|db| (db, Arc::clone(&secrets.secret_store), record, proj_name));
        })
    });
    let Some((db, store, record, proj_name)) = job else {
        return;
    };
    run_in_background(
        move || db.update_secret_metadata(store.as_ref(), record, proj_name.as_deref()),
        |res| {
            batch(|| {
                core().with_untracked(|core| {
                    project_settings().update(|settings| {
                        secrets().update(|secrets| match flatten_worker_result(res) {
                            Ok(saved) => {
                                log::info!(
                                    target: "bruk::secrets",
                                    "secrets.switched_to_agent_and_steps id={} name={:?}",
                                    saved.id,
                                    saved.name
                                );
                                secrets.secrets_error = None;
                                secrets.secrets_feedback = Some(format!(
                                    "'{}' is now {}: the agent and workflow shell steps get it.",
                                    saved.name,
                                    Exposure::AgentAndSteps.label()
                                ));
                                settings.project_settings_error = None;
                                settings.project_settings_feedback =
                                    secrets.secrets_feedback.clone();
                                secrets.refresh_secrets_state(core);
                            }
                            Err(err) => {
                                secrets.secrets_error = Some(err.clone());
                                settings.project_settings_error = Some(err);
                            }
                        })
                    })
                })
            })
        },
    );
}

/// Changes which projects an app secret is shared with; its Keychain item is relabelled on a
/// worker thread.
pub fn update_app_secret_sharing(id: &str, sharing: Sharing) {
    let mut job = None;
    core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            if core.demo_mode {
                return;
            }
            let Some(mut record) = secrets.secrets.iter().find(|r| r.id == id).cloned() else {
                return;
            };
            if let SecretKind::Env {
                scope:
                    EnvScope::App {
                        shared_with: ref mut sh,
                    },
                ..
            } = record.kind
            {
                *sh = sharing;
            } else {
                return;
            }
            job = core
                .db
                .clone()
                .map(|db| (db, Arc::clone(&secrets.secret_store), record));
        })
    });
    let Some((db, store, record)) = job else {
        return;
    };
    run_in_background(
        move || db.update_secret_metadata(store.as_ref(), record, None),
        |res| {
            core().with_untracked(|core| {
                secrets().update(|secrets| match flatten_worker_result(res) {
                    Ok(saved) => {
                        secrets.secrets_error = None;
                        secrets.secrets_feedback =
                            Some(format!("Updated sharing for '{}'.", saved.name));
                        secrets.refresh_secrets_state(core);
                    }
                    Err(err) => {
                        secrets.secrets_error = Some(err);
                    }
                })
            })
        },
    );
}

/// Deletes a secret, and its Keychain item on a worker thread.
pub fn delete_secret_by_id(id: &str) {
    let id = id.to_owned();
    let job = core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            if core.demo_mode {
                return None;
            }
            let name = secrets
                .secrets
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.name.clone())
                .unwrap_or_else(|| id.clone());
            core.db
                .clone()
                .map(|db| (db, Arc::clone(&secrets.secret_store), name))
        })
    });
    let Some((db, store, name)) = job else {
        return;
    };
    let deleting = id.clone();
    run_in_background(
        move || db.delete_secret(store.as_ref(), &deleting),
        move |res| {
            batch(|| {
                core().with_untracked(|core| {
                    project_settings().update(|settings| {
                        secrets().update(|secrets| match flatten_worker_result(res) {
                            Ok(_) => {
                                // Unlink from any project GitHub PAT reference.
                                let affected_projects: Vec<String> = settings
                                    .project_settings
                                    .iter()
                                    .filter(|(_, ps)| {
                                        ps.github_pat_id.as_deref() == Some(id.as_str())
                                    })
                                    .map(|(k, _)| k.clone())
                                    .collect();
                                for pname in affected_projects {
                                    if let Some(ps) = settings.project_settings.get_mut(&pname) {
                                        ps.github_pat_id = None;
                                        ps.github_token_last4 = None;
                                    }
                                    settings.persist_project_settings_by_name(core, &pname);
                                }
                                secrets.secrets_error = None;
                                secrets.secrets_feedback =
                                    Some(format!("Deleted secret '{name}'."));
                                settings.project_settings_error = None;
                                settings.project_settings_feedback =
                                    Some(format!("Deleted secret '{name}'."));
                                log::info!(
                                    target: "bruk::secrets",
                                    "secrets.deleted id={id} name={name:?}"
                                );
                                secrets.refresh_secrets_state(core);
                            }
                            Err(err) => {
                                log::error!(
                                    target: "bruk::secrets",
                                    "secrets.delete_failed id={id} name={name:?} err={err}"
                                );
                                secrets.secrets_error = Some(err.clone());
                                settings.project_settings_error = Some(err);
                            }
                        })
                    })
                })
            })
        },
    );
}

pub fn toggle_project_exclude_app_secret(secret_id: &str) {
    batch(|| {
        core().with_untracked(|core| {
            project_settings().update(|settings_state| {
                secrets().update(|secrets| {
                    let settings = settings_state.ensure_project_settings_mut(core);
                    let excluded = if settings.excluded_app_secrets.contains(secret_id) {
                        settings.excluded_app_secrets.remove(secret_id);
                        false
                    } else {
                        settings.excluded_app_secrets.insert(secret_id.to_owned());
                        true
                    };
                    settings_state.project_settings_error = None;
                    settings_state.project_settings_feedback = Some(if excluded {
                        "Excluded app secret from this project.".to_owned()
                    } else {
                        "Re-included app secret in this project.".to_owned()
                    });
                    settings_state.persist_active_project_settings(core);
                    secrets.refresh_secrets_state(core);
                })
            })
        })
    });
}
