//! A save captures the reviewed destination, selection or binding before leaving the UI thread.
//! Never choose a fallback in response to an error or a changed default.

use std::sync::{Arc, Mutex};

use factory_secrets::{
    CredentialKind, Destination, EnvScope, Exposure, InternalPurpose, MutationKind, SecretKind,
    SecretRecord, SecretResolver, Selection, Sharing, parse_expiry_date,
};
use factory_storage::{ProjectDatabase, StorageError, TwoStoreSecrets};
use factory_types::{IssueSourceAuthMode, current_unix_seconds};
use nsh_core::prelude::*;
use secrecy::SecretString;

use crate::inbox::setup::close_notifications;
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::project_settings;
use crate::secrets::{destinations::sync_setup, secrets};
use crate::state::{AppStateMut, core, update_app_state};

/// Only a Store new or explicit replacement can carry plaintext.
pub struct SecretInput(Input);

enum Input {
    Create(Destination, SecretString),
    Link(Selection),
    Replace(SecretString, Vec<SecretRecord>),
    Expiry,
}

impl SecretInput {
    pub fn create(destination: Destination, value: String) -> Self {
        Self(Input::Create(destination, SecretString::from(value)))
    }

    pub fn link(selection: Selection) -> Self {
        Self(Input::Link(selection))
    }

    /// `affected` is the set the user saw before confirming the replacement.
    pub fn replace(value: String, affected: Vec<SecretRecord>) -> Self {
        Self(Input::Replace(SecretString::from(value), affected))
    }

    pub fn expiry() -> Self {
        Self(Input::Expiry)
    }
}

fn error(message: impl Into<String>) {
    let message = message.into();
    batch(|| {
        secrets().update(|s| {
            s.secrets_feedback = None;
            s.secrets_error = Some(message.clone());
        });
        project_settings().update(|s| {
            s.project_settings_feedback = None;
            s.project_settings_error = Some(message);
        });
    });
}

/// Setup owns the durable, per-operation details. Don't leave an obsolete provider error
/// on the editor after a successful status check.
pub(super) const REVIEW_WRITE: &str = "Review the outstanding secret operation in Inbox › Setup.";

pub(super) fn clear_resolved_message(s: &mut AppStateMut<'_>) {
    if s.secrets.secrets.iter().any(|r| r.pending.is_some()) {
        return;
    }
    if s.secrets.secrets_error.as_deref() == Some(REVIEW_WRITE) {
        s.secrets.secrets_error = None;
    }
    if s.settings.project_settings_error.as_deref() == Some(REVIEW_WRITE) {
        s.settings.project_settings_error = None;
    }
}

/// Duplicate clicks share the same key. A completed operation belongs to its original
/// profile, even if another profile is open by the time the worker answers.
fn submit<T: Send + 'static>(
    key: String,
    id: String,
    work: impl FnOnce(&Mutex<ProjectDatabase>, &SecretResolver) -> Result<T, StorageError>
    + Send
    + 'static,
    finish: impl FnOnce(&mut AppStateMut<'_>, T) -> String + 'static,
    close_form: impl FnOnce() + 'static,
) {
    let Some(db) = core().with_untracked(|c| (!c.demo_mode).then(|| c.db.clone()).flatten()) else {
        error("Open a Bruk folder outside Demo Mode to change secrets.");
        return;
    };
    if secrets().with_untracked(|s| s.db_path_change_pending.is_some()) {
        error("Confirm the database move or copy in Settings › Secrets first.");
        return;
    }
    let resolver = secrets().with_untracked(|s| s.secret_resolver.clone());
    let mut started = false;
    secrets().update(|s| started = s.secret_saves.insert(key.clone()));
    if !started {
        return;
    }
    let worker = resolver.clone();
    run_in_background(
        "saving a secret",
        move || work(&db, &worker),
        move |answer| {
            if !secrets().with_untracked(|s| Arc::ptr_eq(&resolver, &s.secret_resolver)) {
                return;
            }
            let mut close = false;
            update_app_state(|s| {
                s.secrets.secret_saves.remove(&key);
                // Include uncertain outcomes. A missing reply must still leave an inspectable row.
                s.secrets.refresh_secrets_state(s.core);
                match flatten_worker_result(answer) {
                    Ok(result) => {
                        let message = finish(s, result);
                        s.secrets.secrets_error = None;
                        s.secrets.secrets_feedback = Some(message.clone());
                        s.settings.project_settings_error = None;
                        s.settings.project_settings_feedback = Some(message);
                        close = true;
                    }
                    Err(mut err) => {
                        if s.secrets
                            .secrets
                            .iter()
                            .any(|r| r.id == id && r.pending.is_some())
                        {
                            // The row now owns recovery. Retire the old input so another Save
                            // cannot accidentally become a second attempt.
                            close = true;
                            err = REVIEW_WRITE.into();
                        }
                        s.secrets.secrets_feedback = None;
                        s.secrets.secrets_error = Some(err.clone());
                        s.settings.project_settings_feedback = None;
                        s.settings.project_settings_error = Some(err);
                    }
                }
                sync_setup(
                    s.inbox,
                    s.core,
                    &s.secrets.secrets,
                    &s.secrets.destinations,
                    false,
                );
            });
            if close {
                close_form()
            }
        },
    );
}

pub fn create_app_secret(
    name: &str,
    input: SecretInput,
    sharing: Sharing,
    expiry: &str,
    on_saved: impl FnOnce() + 'static,
) {
    let record = SecretRecord::new_keychain(
        name.trim(),
        SecretKind::Env {
            scope: EnvScope::App {
                shared_with: sharing,
            },
            exposure: Exposure::AgentAndSteps,
        },
        current_unix_seconds(),
    );
    save(record, true, input, expiry, None, on_saved);
}

pub fn create_project_secret(
    name: &str,
    input: SecretInput,
    expiry: &str,
    on_saved: impl FnOnce() + 'static,
) {
    let Some(pid) = core().with_untracked(|c| c.project_id_by_name(&c.selected_project_name()))
    else {
        error("No persisted project selected.");
        return;
    };
    let record = SecretRecord::new_keychain(
        name.trim(),
        SecretKind::Env {
            scope: EnvScope::Project(pid),
            exposure: Exposure::AgentAndSteps,
        },
        current_unix_seconds(),
    );
    save(record, true, input, expiry, None, on_saved);
}

fn credential(name: &str, kind: CredentialKind) -> SecretRecord {
    SecretRecord::new_keychain(
        name.trim(),
        SecretKind::Internal {
            purpose: InternalPurpose::Credential { credential: kind },
        },
        current_unix_seconds(),
    )
}

pub fn create_credential(
    name: &str,
    kind: CredentialKind,
    input: SecretInput,
    expiry: &str,
    on_saved: impl FnOnce() + 'static,
) {
    save(credential(name, kind), true, input, expiry, None, on_saved);
}

pub fn update_secret(
    record: SecretRecord,
    input: SecretInput,
    expiry: &str,
    on_saved: impl FnOnce() + 'static,
) {
    save(record, false, input, expiry, None, on_saved);
}

/// Inline GitHub sign-in uses the very same editor as Add Credential. The issue source and
/// its settings are independent. A different sign-in selected during a write wins.
pub fn set_project_github_token(
    existing: Option<SecretRecord>,
    input: SecretInput,
    expiry: &str,
    on_saved: impl FnOnce() + 'static,
) {
    let previous = core().with_untracked(|c| {
        project_settings().with_untracked(|s| s.active_project_settings_clone(c))
    });
    let project = previous.project_name.clone();
    if core().with_untracked(|c| c.demo_mode) {
        project_settings().update(|s| {
            core().with_untracked(|c| {
                s.ensure_project_settings_mut(c).github_auth_mode =
                    IssueSourceAuthMode::PersonalToken;
            })
        });
        on_saved();
        return;
    }
    let creating = existing.is_none();
    let record = match existing {
        Some(r)
            if r.is_github_token()
                && previous.github_auth_mode == IssueSourceAuthMode::PersonalToken
                && previous.github_pat_id.as_ref() == Some(&r.id) =>
        {
            r
        }
        Some(_) => {
            error("The selected GitHub token changed. Open the editor again.");
            return;
        }
        None => {
            let base = format!("{project} GitHub token");
            let mut name = base.clone();
            let mut n = 2;
            let taken = super::credentials();
            while taken.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
                name = format!("{base} ({n})");
                n += 1;
            }
            credential(&name, CredentialKind::GitHubToken)
        }
    };
    save(
        record,
        creating,
        input,
        expiry,
        Some((project, previous.github_auth_mode, previous.github_pat_id)),
        on_saved,
    );
}

type ProjectSignIn = (String, IssueSourceAuthMode, Option<String>);

fn save(
    mut record: SecretRecord,
    creating: bool,
    input: SecretInput,
    expiry: &str,
    github: Option<ProjectSignIn>,
    on_saved: impl FnOnce() + 'static,
) {
    let expires = match parse_expiry_date(expiry) {
        Ok(e) => e,
        Err(e) => {
            error(e);
            return;
        }
    };
    let expiry_only = matches!(input.0, Input::Expiry);
    if expiry_only && expires == record.expires_on {
        error("Enter the new value.");
        return;
    }
    record.expires_on = expires;
    let project = record.project_id().and_then(|pid| {
        core().with_untracked(|c| c.registered_project(pid).map(|p| p.name.clone()))
    });
    if creating != matches!(input.0, Input::Create(_, _)) && !matches!(input.0, Input::Link(_)) {
        error("Check the selected item and store before saving.");
        return;
    }
    let key = if creating {
        format!(
            "create:{:?}:{}:{}",
            record.project_id(),
            record.credential_kind().is_some(),
            record.name.to_ascii_lowercase()
        )
    } else {
        format!("update:{}", record.id)
    };
    submit(
        key,
        record.id.clone(),
        move |db, resolver| match input.0 {
            Input::Create(destination, value) => {
                db.create_managed(resolver, record, &destination, &value, project.as_deref())
            }
            Input::Link(selection) if creating => db.link_secret(resolver, record, &selection),
            Input::Link(selection) => db.relink_secret(resolver, &record, &selection),
            Input::Replace(value, affected) => {
                db.replace_managed(resolver, &record, &value, &affected)
            }
            Input::Expiry => db.sqlite_step(|db| {
                if !db.get_secret(&record.id)?.is_some_and(|row| {
                    row.revision == record.revision && row.binding == record.binding
                }) {
                    return Err(StorageError::Secret(
                        "The secret changed. Open the editor again.".into(),
                    ));
                }
                db.set_secret_expiry(&record.id, expires)
            }),
        },
        move |s, saved| {
            if !expiry_only {
                let cleared = s.inbox.inbox.clear_secret_problems(|p| {
                    p.secret_id.as_ref() == Some(&saved.id)
                        || (p.secret_id.is_none()
                            && p.secret_name
                                .as_deref()
                                .is_some_and(|n| n.eq_ignore_ascii_case(&saved.name))
                            && (saved.project_id().is_none() || p.project_id == saved.project_id()))
                });
                close_notifications(cleared);
                s.inbox.sync_inbox_selection_and_drafts();
            }
            if let Some((project, auth, token)) = github
                && let Some(settings) = s.settings.project_settings.get_mut(&project)
                && settings.github_auth_mode == auth
                && settings.github_pat_id == token
            {
                settings.github_auth_mode = IssueSourceAuthMode::PersonalToken;
                settings.github_pat_id = Some(saved.id.clone());
                s.settings
                    .persist_project_settings_by_name(s.core, &project);
            }
            let what = match saved.credential_kind() {
                Some(CredentialKind::Other) => "credential",
                Some(kind) => kind.label(),
                None if saved.project_id().is_some() => "secret",
                None => "app secret",
            };
            if expiry_only {
                format!("Updated the expiry date of '{}'.", saved.name)
            } else if !creating {
                format!("Updated '{}'.", saved.name)
            } else if saved.binding.origin == factory_secrets::SecretOrigin::Linked {
                format!(
                    "Linked {what} '{}' to {}.",
                    saved.name,
                    saved.display_label()
                )
            } else {
                format!(
                    "Saved {what} '{}' in {}.",
                    saved.name, saved.binding.store_label
                )
            }
        },
        on_saved,
    );
}

pub fn delete_secret_by_id(id: &str) {
    if let Some(record) =
        secrets().with_untracked(|s| s.secrets.iter().find(|r| r.id == id).cloned())
    {
        remove(record, false);
    }
}

/// Called only by the explicit, separate confirmation for this exact binding.
pub fn delete_remote_secret(confirmed: SecretRecord) {
    remove(confirmed, true);
}

fn remove(record: SecretRecord, remote: bool) {
    let id = record.id.clone();
    let host = crate::host::module_host();
    let what = if remote || record.binding.is_keychain() {
        "Deleted"
    } else if record.binding.origin == factory_secrets::SecretOrigin::Linked {
        "Unlinked"
    } else {
        "Removed"
    };
    let name = record.name.clone();
    submit(
        format!("remove:{id}"),
        id.clone(),
        move |db, resolver| {
            if remote {
                db.delete_remote(resolver, &record)?
            } else {
                db.remove_local(resolver, &record)?
            }
            if let Some(host) = host
                && host.forget_secret(&record.id).is_err()
            {
                log::warn!(target:"bruk::secrets", "secrets.picker_cleanup_failed");
            }
            Ok(())
        },
        move |s, ()| {
            clear_project_tokens(s, &id);
            format!("{what} secret '{name}'.")
        },
        || {},
    );
}

pub(crate) fn clear_project_tokens(s: &mut AppStateMut<'_>, id: &str) {
    let affected = s
        .settings
        .project_settings
        .iter_mut()
        .filter_map(|(project, ps)| {
            if ps.github_pat_id.as_deref() == Some(id) {
                ps.github_pat_id = None;
                Some(project.clone())
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    for project in affected {
        s.settings
            .persist_project_settings_by_name(s.core, &project);
    }
}

pub fn abandon_secret_operation(record: SecretRecord) {
    let id = record.id.clone();
    let create = record
        .pending
        .as_ref()
        .is_some_and(|p| p.kind == MutationKind::Create);
    submit(
        format!("remove:{id}"),
        id.clone(),
        move |db, resolver| db.abandon_operation(resolver, &record),
        move |s, ()| {
            if create {
                clear_project_tokens(s, &id);
            }
            "Discarded the operation locally. The vault was not changed.".to_owned()
        },
        || {},
    );
}

/// Update local metadata on the same worker path as a value save. Only Keychain needs a
/// corresponding label update. No external value or reference is sent for a metadata edit.
fn edit_metadata(id: &str, edit: impl FnOnce(&mut SecretRecord) -> Option<String>) {
    let Some((mut record, store)) = secrets().with_untracked(|s| {
        s.secrets
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .map(|r| (r, Arc::clone(&s.secret_store)))
    }) else {
        return;
    };
    let Some(message) = edit(&mut record) else {
        return;
    };
    let project = record.project_id().and_then(|pid| {
        core().with_untracked(|c| c.registered_project(pid).map(|p| p.name.clone()))
    });
    submit(
        format!("update:{id}"),
        id.to_owned(),
        move |db, _| db.update_secret_metadata(store.as_ref(), record, project.as_deref()),
        move |_, _| message,
        || {},
    );
}

/// Switch from "MCP servers only" (no longer delivered) to "Agent and steps".
pub fn switch_secret_to_agent_and_steps(id: &str) {
    edit_metadata(id, |record| {
        let SecretKind::Env { exposure, .. } = &mut record.kind else {
            return None;
        };
        if *exposure == Exposure::AgentAndSteps {
            return None;
        }
        *exposure = Exposure::AgentAndSteps;
        Some(format!(
            "'{}' is now {}: the agent and workflow shell steps get it.",
            record.name,
            exposure.label()
        ))
    });
}

pub fn update_app_secret_sharing(id: &str, sharing: Sharing) {
    edit_metadata(id, |record| {
        let SecretKind::Env {
            scope: EnvScope::App { shared_with },
            ..
        } = &mut record.kind
        else {
            return None;
        };
        *shared_with = sharing;
        Some(format!("Updated sharing for '{}'.", record.name))
    });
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
                    log::info!(target: "bruk::secrets", "secrets.exclusion_changed project={:?} secret_id={secret_id} excluded={excluded}", core.selected_project_name());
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
