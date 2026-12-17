//! Live destinations and recovery. A refresh may ask about a mutation, never repeat it.

use factory_config::PreferencesTab;
use factory_module_api::secret_provider::{FindRequest, Operation};
use factory_secrets::{
    CancellationToken, Destination, PendingOutcome, SecretFix, SecretProblem, SecretRecord,
    SelectionPage,
};
use factory_storage::TwoStoreSecrets;
use factory_types::default_provider;
use nsh_core::prelude::*;
use uuid::Uuid;

use super::secrets;
use crate::{
    host::{is_current_host, module_host},
    inbox::{
        Inbox,
        setup::{McpProblemContext, close_notifications},
    },
    jobs::{flatten_worker_result, run_in_background},
    preferences::{open_preferences_tab, set_preferences_page},
    state::{Core, core, update_app_state},
};

pub type StoreKey = (String, String);

pub fn secret_providers() -> Vec<(String, String)> {
    secrets().with(|s| s.inventory.clone())
}

pub fn secret_destinations() -> Vec<Destination> {
    secrets().with(|s| s.destinations.clone())
}

/// Identifies a discovery in one profile. A query can outlive the view that issued it.
pub fn secret_discovery() -> Uuid {
    secrets().with(|s| s.discovery)
}

pub fn preferred_secret_store() -> StoreKey {
    core()
        .with(|c| c.preferences.secrets.preferred_store.clone())
        .unwrap_or_else(|| {
            (
                factory_secrets::KEYCHAIN_MODULE.into(),
                factory_secrets::KEYCHAIN_STORE.into(),
            )
        })
}

pub fn prefer_secret_store(key: StoreKey) {
    update_app_state(|s| {
        if !s.core.demo_mode
            && s.secrets.destinations.iter().any(|d| {
                d.module == key.0
                    && d.store.id == key.1
                    && d.store.error.is_none()
                    && d.store.supports(Operation::Create)
            })
        {
            s.core.preferences.secrets.preferred_store = Some(key);
            s.core.persist_preferences(s.prefs_window, s.secrets);
        }
    });
}

pub fn open_secret_provider(module: &str) {
    batch(|| {
        open_preferences_tab(PreferencesTab::Modules);
        // A disabled package has no live settings entry. Focus its installation page
        // so the person can review and enable that provider.
        if !secrets().with_untracked(|s| s.inventory.iter().any(|(id, _)| id == module)) {
            crate::module_pages::select_module(module);
        }
        set_preferences_page(PreferencesTab::Modules, Some(module.to_owned()));
    });
}

/// The UI holds only typed selections, not free-form references it could turn into links.
pub fn find_secret(
    destination: Destination,
    request: FindRequest,
    cancel: CancellationToken,
    done: impl FnOnce(Result<SelectionPage, String>) + 'static,
) {
    let (resolver, discovery) =
        secrets().with_untracked(|s| (s.secret_resolver.clone(), s.discovery));
    let worker = cancel.clone();
    run_in_background(
        "looking up vault items",
        move || resolver.find(&destination, request, &worker),
        move |answer| {
            if !cancel.is_cancelled() && secrets().with_untracked(|s| s.discovery == discovery) {
                done(flatten_worker_result(answer));
            }
        },
    );
}

pub fn refresh_secret_destinations() {
    let Some(host) = module_host().filter(is_current_host) else {
        return;
    };
    let Some(db) = core().with_untracked(|c| (!c.demo_mode).then(|| c.db.clone()).flatten()) else {
        return;
    };
    let discovery = Uuid::new_v4();
    let active = host.clone();
    let resolver = secrets().with_untracked(|s| s.secret_resolver.clone());
    secrets().update(|s| s.discovery = discovery);
    run_in_background(
        "checking secret stores",
        move || {
            let inventory = resolver.inventory();
            let destinations = resolver.destinations();
            let before = resolver.snapshot();
            let checked = db.reconcile_operations(&resolver);
            let after = resolver.snapshot();
            for row in &before.records {
                if row.pending.is_some() && after.find_by_id(&row.id).is_none() {
                    let _ = active.forget_secret(&row.id);
                }
            }
            (inventory, destinations, checked)
        },
        move |answer| {
            if !is_current_host(&host) || !secrets().with_untracked(|s| s.discovery == discovery) {
                return;
            }
            update_app_state(|s| {
                match answer {
                    Ok((inventory, destinations, checked)) => {
                        s.secrets.inventory = inventory;
                        s.secrets.destinations = destinations;
                        if checked.is_err() {
                            s.secrets.secrets_error = Some(
                                "Could not check outstanding writes. Refresh to check again."
                                    .into(),
                            );
                        }
                    }
                    Err(_) => {
                        s.secrets.destinations.clear();
                        s.secrets.secrets_error = Some("Could not refresh secret stores.".into());
                    }
                }
                let outstanding = s
                    .secrets
                    .secrets
                    .iter()
                    .filter(|r| r.pending.is_some())
                    .map(|r| r.id.clone())
                    .collect::<Vec<_>>();
                s.secrets.refresh_secrets_state(s.core);
                for id in outstanding {
                    if !s.secrets.secrets.iter().any(|r| r.id == id) {
                        super::edit::clear_project_tokens(s, &id);
                    }
                }
                super::edit::clear_resolved_message(s);
                sync_setup(
                    s.inbox,
                    s.core,
                    &s.secrets.secrets,
                    &s.secrets.destinations,
                    true,
                );
            });
        },
    );
}

pub fn affected_secrets(record: &SecretRecord) -> Vec<SecretRecord> {
    secrets().with(|s| {
        s.secrets
            .iter()
            .filter(|r| r.id != record.id && record.binding.same_item(&r.binding))
            .cloned()
            .collect()
    })
}

/// When a provider adds delete support, older bindings may still lack an item ID.
/// Their fields could belong to the proposed deletion target.
pub fn unidentified_bindings(record: &SecretRecord) -> bool {
    secrets().with(|s| {
        s.secrets.iter().any(|other| {
            other.id != record.id
                && other.binding.module == record.binding.module
                && other.binding.store == record.binding.store
                && other.binding.item_id.is_none()
        })
    })
}

pub fn secret_scope(record: &SecretRecord) -> String {
    if let Some(id) = record.project_id() {
        return core()
            .with(|c| c.factory.project(id).map(|p| p.name.clone()))
            .unwrap_or_else(|| format!("Project {id}"));
    }
    record
        .credential_kind()
        .map(|k| k.label())
        .unwrap_or("App")
        .to_owned()
}

/// Only list projects that inherit this binding. Overrides and exclusions win.
pub fn secret_projects(record: &SecretRecord) -> Vec<String> {
    if record.is_github_token() {
        return super::projects_using_github_token(&record.id);
    }
    let factory_secrets::SecretKind::Env { scope, exposure } = &record.kind else {
        return vec![];
    };
    if !exposure.is_delivered() {
        return vec![];
    }
    core().with(|c| {
        super::project_settings().with(|settings| {
            secrets().with(|s| {
                c.factory
                    .projects()
                    .iter()
                    .filter(|project| match scope {
                        factory_secrets::EnvScope::Project(id) => project.id == *id,
                        factory_secrets::EnvScope::App { shared_with } => {
                            shared_with.includes_project(project.id)
                                && !settings
                                    .project_settings
                                    .get(&project.name)
                                    .is_some_and(|p| p.excluded_app_secrets.contains(&record.id))
                                && !s.secrets.iter().any(|r| {
                                    r.project_id() == Some(project.id)
                                        && r.name.eq_ignore_ascii_case(&record.name)
                                })
                        }
                    })
                    .map(|p| p.name.clone())
                    .collect()
            })
        })
    })
}

pub fn secret_repair(record: &SecretRecord, destinations: &[Destination]) -> Option<String> {
    // The initial discovery may still be in flight.
    if record.binding.is_keychain()
        && destinations.is_empty()
        && record.pending.is_none()
        && super::keychain_provider_enabled()
    {
        return None;
    }
    status(record, destinations).or_else(|| {
        crate::inbox::inbox().with(|i| {
            i.inbox.pending.iter().find_map(|r| match &r.body {
                factory_config::AttentionRequestBody::SecretProblem(p)
                    if p.problem.secret_id.as_ref() == Some(&record.id) =>
                {
                    Some(p.problem.reason.clone())
                }
                _ => None,
            })
        })
    })
}

fn status(record: &SecretRecord, destinations: &[Destination]) -> Option<String> {
    if let Some(pending) = &record.pending {
        let state = match pending.outcome {
            PendingOutcome::Pending => "is pending. Check again later.",
            PendingOutcome::Unknown => "is unconfirmed. Inspect the vault before continuing.",
            PendingOutcome::Failed => "failed. Retry explicitly or discard the operation.",
        };
        return Some(format!(
            "{:?} in {} {state}",
            pending.kind, record.binding.store_label
        ));
    }
    match destinations
        .iter()
        .find(|d| d.module == record.binding.module && d.store.id == record.binding.store)
    {
        Some(d) => d.store.error.map(|e| e.to_string()),
        None => Some(
            "Store unavailable. Enable or reconnect the provider in Settings › Modules.".to_owned(),
        ),
    }
}

/// Rebuild Setup from durable metadata, even if a module has disappeared. Leave unrelated
/// read problems (for example a missing field) alone.
pub(crate) fn sync_setup(
    inbox: &mut Inbox,
    core: &Core,
    records: &[SecretRecord],
    destinations: &[Destination],
    rechecked: bool,
) {
    let notices = records
        .iter()
        .filter_map(|r| {
            let reason = status(r, destinations)?;
            let problem = SecretProblem {
                project_id: r.project_id(),
                secret_id: Some(r.id.clone()),
                secret_name: Some(r.name.clone()),
                provider_id: Some(r.binding.module.clone()),
                reason: format!("Secret store · {reason}"),
                fix: if r.pending.is_some()
                    || r.binding.is_keychain()
                        && destinations.iter().any(|d| d.module == r.binding.module)
                {
                    SecretFix::EditSecret(r.id.clone())
                } else {
                    SecretFix::OpenProviderSettings(r.binding.module.clone())
                },
                blocking: true,
            };
            Some(problem)
        })
        .collect::<Vec<_>>();
    let cleared = inbox.inbox.clear_secret_problems(|p| {
        (p.reason.starts_with("Secret store · ") && !notices.contains(p))
            || (rechecked
                && matches!(p.fix, SecretFix::OpenProviderSettings(_))
                && p.secret_id.as_ref().is_some_and(|id| {
                    records
                        .iter()
                        .any(|r| &r.id == id && status(r, destinations).is_none())
                }))
            || (p.reason.contains("write could not be confirmed")
                && p.secret_id
                    .as_ref()
                    .is_some_and(|id| records.iter().any(|r| &r.id == id && r.pending.is_none())))
            || p.secret_id
                .as_deref()
                .is_some_and(|id| !records.iter().any(|r| r.id == id))
    });
    if !cleared.is_empty() {
        close_notifications(cleared);
        inbox.sync_inbox_selection_and_drafts();
    }
    for problem in notices {
        let project = problem.project_id.and_then(|id| core.factory.project(id));
        let _ = inbox.file_secret_problem(
            McpProblemContext {
                project_name: project.map_or("App", |p| p.name.as_str()),
                context_label: "Secrets".into(),
                where_label: "Work using this secret".into(),
                run_number: 0,
                provider: default_provider(),
            },
            &problem,
        );
    }
}
