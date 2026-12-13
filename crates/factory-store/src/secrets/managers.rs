//! Secret managers: generic command managers.

use factory_secrets::{CommandManagerConfig, ManagerId, SecretId};
use nsh_core::prelude::*;

use crate::preferences::preferences_window;
use crate::secrets::keychain::delete_secrets_in_background;
use crate::secrets::secrets;
use crate::state::core;

pub fn upsert_command_manager(config: CommandManagerConfig) -> bool {
    let mut ok = false;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    if config.id.trim().is_empty()
                        || config.name.trim().is_empty()
                        || config.program.trim().is_empty()
                    {
                        secrets.secrets_error =
                            Some("Manager ID, display name, and program are required.".to_owned());
                        return;
                    }
                    if config.id.eq_ignore_ascii_case("keychain") {
                        secrets.secrets_error =
                            Some("That manager ID is reserved for a built-in provider.".to_owned());
                        return;
                    }
                    let list = &mut core.preferences.secrets.command_managers;
                    match list.iter_mut().find(|m| m.id == config.id) {
                        Some(existing) => {
                            *existing = config.clone();
                            log::info!(target: "bruk::secrets", "secrets.manager.changed manager={}", config.id);
                        }
                        None => {
                            list.push(config.clone());
                            log::info!(target: "bruk::secrets", "secrets.manager.added manager={}", config.id);
                        }
                    }
                    secrets.secrets_error = None;
                    secrets.secrets_feedback =
                        Some(format!("Saved command manager '{}'.", config.name));
                    core.persist_preferences(prefs_window, secrets);
                    ok = true;
                })
            })
        })
    });
    ok
}

/// Removes a command manager; the secrets its auth variables read, and their Keychain items, are
/// deleted on a worker thread.
pub fn remove_command_manager(id: &str) {
    let mut removed_auth: Vec<SecretId> = Vec::new();
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    removed_auth = core
                        .preferences
                        .secrets
                        .command_managers
                        .iter()
                        .filter(|m| m.id == id)
                        .flat_map(|m| m.auth_env.values().cloned())
                        .collect();
                    let list = &mut core.preferences.secrets.command_managers;
                    let before = list.len();
                    list.retain(|m| m.id != id);
                    if list.len() != before {
                        log::info!(target: "bruk::secrets", "secrets.manager.removed manager={id}");
                    }
                    secrets.secrets_error = None;
                    secrets.secrets_feedback = Some(format!("Removed command manager '{id}'."));
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    delete_secrets_in_background(removed_auth);
}

pub fn available_secret_managers() -> Vec<(ManagerId, String)> {
    core().with(|s| {
        let mut out = Vec::new();
        for mgr in &s.preferences.secrets.command_managers {
            if mgr.enabled {
                out.push((mgr.id.clone(), mgr.name.clone()));
            }
        }
        out
    })
}
