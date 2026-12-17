//! The Preferences window and the app-wide preferences it edits.

pub(crate) mod appearance;
pub(crate) mod machines;

use std::collections::BTreeMap;

use factory_config::{
    AppPreferences, DefaultLandingView, PreferencesTab, ProjectSettings, display_with_tilde,
};
use factory_module_api::agent::AccountRef;
use factory_secrets::SecretId;
use factory_types::{AgentProviderId, AppearanceSettings, ProviderLabel, expand_tilde};
use nsh_core::prelude::*;

use crate::agent_pages::refresh_agent_module_status;
use crate::events::{AppEvent, publish};
use crate::host::{check_agents_async, module_host_slot};
use crate::preferences::appearance::apply_appearance_settings;
use crate::secrets::keychain::delete_secrets_in_background;
use crate::secrets::{Secrets, secrets};
use crate::state::{Core, core};

/// The Preferences window: whether it is open, its tab, and its messages.
#[derive(Clone, Default)]
pub(crate) struct PreferencesWindow {
    pub(crate) preferences_open: bool,
    pub(crate) preferences_focused: bool,
    pub(crate) preferences_tab: PreferencesTab,
    /// A module's settings opened directly under its section in the sidebar.
    pub(crate) preferences_module: Option<String>,
    pub(crate) selected_provider_id: String,
    pub(crate) selected_prefs_machine_id: Option<u64>,
    pub(crate) preferences_feedback: Option<String>,
    pub(crate) preferences_error: Option<String>,
}

/// The signal that holds [`PreferencesWindow`]: what reads it draws again when it changes, and only then.
pub(crate) fn preferences_window() -> Signal<PreferencesWindow> {
    global::<PreferencesWindow>()
}

/// Log the name alone, even for fields such as directories and SSH_AUTH_SOCK.
fn set_preference<T: PartialEq>(field: &'static str, current: &mut T, next: T) {
    if *current != next {
        *current = next;
        log::info!(target: "bruk::preferences", "preferences.changed field={field}");
    }
}

fn toggle_preference(field: &'static str, current: &mut bool) {
    set_preference(field, current, !*current);
}

impl Core {
    /// Saves Preferences in the database, and says so to this Bruk's subscribers
    /// ([`AppEvent::SettingsSaved`]), or shows why it couldn't.
    pub(crate) fn persist_preferences(
        &mut self,
        prefs_window: &mut PreferencesWindow,
        secrets: &mut Secrets,
    ) {
        let to_save = if self.demo_mode {
            let real = self
                .saved_real_preferences
                .get_or_insert_with(AppPreferences::empty);
            real.general = self.preferences.general.clone();
            real.appearance = self.preferences.appearance.clone();
            real.machines = self.preferences.machines.clone();
            real.advanced = self.preferences.advanced.clone();
            real.secrets = self.preferences.secrets.clone();
            real.demo_mode = false;
            let mut persisted = real.clone();
            persisted.demo_mode = true;
            persisted
        } else {
            self.preferences.clone()
        };

        let mut saved = false;
        if let Some(db_arc) = self.db.as_ref()
            && let Ok(db) = db_arc.lock()
        {
            match db.save_preferences(&to_save) {
                Ok(()) => saved = true,
                Err(err) => {
                    log::error!(target: "bruk::storage", "db.save_preferences_failed err={}", err.diagnostic());
                    prefs_window.preferences_error =
                        Some(format!("Could not save preferences: {err}"));
                }
            }
        }
        secrets.refresh_secrets_state(self);
        if saved {
            publish(AppEvent::SettingsSaved);
        }
    }
}

/// The agent Settings › Providers opens on: the first one added, or none.
pub(crate) fn default_selected_provider_id(prefs: &AppPreferences) -> String {
    prefs
        .agent_accounts()
        .first()
        .map(|account| account.id.clone())
        .unwrap_or_default()
}

impl Core {
    /// The agents the user added, and where the module host that runs their workflow steps and
    /// chat turns is kept. Each step and turn takes the host when its session opens.
    pub(crate) fn agent_modules(&self) -> factory_modules::AgentModules {
        factory_modules::AgentModules::new(
            module_host_slot(),
            self.preferences
                .agent_accounts()
                .into_iter()
                .map(|account| account.provider.clone()),
        )
    }

    /// The extra environment every agent process gets: the project's variables, plus the
    /// `SSH_AUTH_SOCK` from Preferences when one is set (a project's own value wins).
    pub(crate) fn agent_env(&self, settings: Option<&ProjectSettings>) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = settings
            .map(|settings| {
                settings
                    .env_vars
                    .iter()
                    .filter(|var| !var.is_secret && !var.key.trim().is_empty())
                    .map(|var| (var.key.clone(), var.value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        self.preferences.advanced.apply_agent_env(&mut env);
        env
    }
}

pub fn preferences_open() -> bool {
    preferences_window().with(|s| s.preferences_open)
}

pub fn preferences_focused() -> bool {
    preferences_window().with(|s| s.preferences_focused)
}

pub fn set_preferences_focused(focused: bool) {
    preferences_window().update(|s| {
        s.preferences_focused = focused;
    });
    if focused {
        // People can have changed it in Finder meanwhile.
        crate::folder_icon::look_at_folder_icon();
    }
}

pub fn open_preferences() {
    // There's nothing to set while Bruk is being reset.
    if crate::reset::resetting_now() {
        return;
    }
    preferences_window().update(|s| {
        s.preferences_open = true;
        s.preferences_focused = true;
        s.preferences_error = None;
    });
}

/// Falls back to the default tab when `tab` is hidden by a build flag.
fn available_preferences_tab(tab: PreferencesTab) -> PreferencesTab {
    if tab.is_available() {
        tab
    } else {
        PreferencesTab::default()
    }
}

/// Opens Preferences on Settings › Providers, where agents are added.
pub fn open_providers_preferences() {
    open_preferences_tab(PreferencesTab::Providers);
}

/// Opens Preferences on Settings › Modules, where modules are turned on and off.
pub fn open_modules_preferences() {
    open_preferences_tab(PreferencesTab::Modules);
}

/// Opens Preferences on `provider`'s page in Settings › Providers, where it's installed and
/// signed in.
pub fn open_agent_page(provider: &AgentProviderId) {
    open_providers_preferences();
    select_provider(
        preferences()
            .agent_account_for(provider)
            .map(|a| a.id.clone())
            .unwrap_or_else(|| provider.as_str().to_owned()),
    );
}

/// Adds `provider` in Settings › Providers and opens Preferences on its page there, saying so.
pub fn add_agent_in_providers(provider: &AgentProviderId) {
    open_providers_preferences();
    add_agent_account(provider);
}

pub fn open_preferences_tab(tab: PreferencesTab) {
    if crate::reset::resetting_now() {
        return;
    }
    let tab = available_preferences_tab(tab);
    preferences_window().update(|s| {
        s.preferences_tab = tab;
        s.preferences_module = None;
        s.preferences_open = true;
        s.preferences_focused = true;
        s.preferences_error = None;
        s.preferences_feedback = None;
    });
}

pub fn close_preferences() {
    preferences_window().update(|s| {
        s.preferences_open = false;
        s.preferences_focused = false;
        s.preferences_error = None;
        s.preferences_feedback = None;
    });
    crate::reset::cancel_reset();
    // Agent module pages are read again when Preferences opens next.
    crate::agent_pages::forget_agent_module_pages(None);
}

pub fn preferences_tab() -> PreferencesTab {
    preferences_window().with(|s| s.preferences_tab)
}

pub fn preferences_module() -> Option<String> {
    preferences_window().with(|s| s.preferences_module.clone())
}

pub fn set_preferences_tab(tab: PreferencesTab) {
    set_preferences_page(tab, None);
}

pub fn set_preferences_page(tab: PreferencesTab, module: Option<String>) {
    let tab = available_preferences_tab(tab);
    crate::reset::cancel_reset();
    preferences_window().update(|s| {
        s.preferences_tab = tab;
        s.preferences_module = module;
        s.preferences_error = None;
        s.preferences_feedback = None;
    });
}

pub fn preferences() -> AppPreferences {
    core().with(|s| s.preferences.clone())
}

pub fn selected_provider_id() -> String {
    preferences_window().with(|s| s.selected_provider_id.clone())
}

pub fn select_provider(id: String) {
    preferences_window().update(|s| {
        s.selected_provider_id = id;
        s.preferences_error = None;
        s.preferences_feedback = None;
    });
}

pub fn preferences_error() -> Option<String> {
    preferences_window().with(|s| s.preferences_error.clone())
}

pub fn preferences_feedback() -> Option<String> {
    preferences_window().with(|s| s.preferences_feedback.clone())
}

pub fn clear_preferences_messages() {
    preferences_window().update(|s| {
        s.preferences_error = None;
        s.preferences_feedback = None;
    });
}

/// Adds an agent to Settings › Providers and selects it. Its module is checked off
/// the UI thread, so its row says whether it needs installing or signing in.
pub fn add_agent_account(provider: &AgentProviderId) {
    // An old transcript with no matching login must never bind to a newly added login.
    let has_legacy_chat = crate::chats::chats().with_untracked(|chats| {
        chats
            .chat_sessions
            .values()
            .any(|chat| &chat.provider == provider && chat.pinned_account() == provider.as_str())
    });
    let mut check_module = false;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let new = !core.preferences.agent_accounts().iter().any(|a| &a.provider == provider);
                    prefs_window.selected_provider_id = if new && has_legacy_chat {
                        match core.preferences.add_named_agent_account(provider, &provider.label()) {
                            Ok(id) => id,
                            Err(err) => {
                                prefs_window.preferences_error = Some(err.to_string());
                                return;
                            }
                        }
                    } else {
                        core.preferences.add_agent_account(provider)
                    };
                    prefs_window.preferences_error = None;
                    if new {
                        log::info!(target: "bruk::preferences", "preferences.changed field=agents op=add agent={}", provider.as_str());
                        prefs_window.preferences_feedback =
                            Some(format!("Added {}.", provider.label()));
                        core.persist_preferences(prefs_window, secrets);
                    }
                    check_module = !core.demo_mode;
                })
            })
        })
    });
    if check_module {
        refresh_agent_module_status(provider);
    }
}

/// Edits persist only after validation. Keep the user's draft and the selected account on error.
fn edit_account(
    edit: impl FnOnce(
        &mut AppPreferences,
    ) -> Result<Option<String>, factory_config::preferences::PreferencesError>,
) -> bool {
    let mut saved = false;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|window| {
                secrets().update(|secrets| {
                    let previous = core.preferences.clone();
                    window.preferences_feedback = None;
                    window.preferences_error = None;
                    match edit(&mut core.preferences) {
                        Ok(selected) => {
                            core.persist_preferences(window, secrets);
                            if window.preferences_error.is_some() {
                                core.preferences = previous;
                                return;
                            }
                            if let Some(id) = selected {
                                window.selected_provider_id = id;
                            }
                            saved = true;
                        }
                        Err(err) => window.preferences_error = Some(err.to_string()),
                    }
                })
            })
        })
    });
    saved
}

pub fn add_named_agent_account(provider: &AgentProviderId, name: &str) -> bool {
    let Some(host) = module_host_slot().current() else {
        return false;
    };
    if !host
        .agent(provider.as_str())
        .is_some_and(|a| a.descriptor.supports_accounts())
    {
        return false;
    }
    let added = edit_account(|prefs| prefs.add_named_agent_account(provider, name).map(Some));
    if added && !core().with_untracked(|s| s.demo_mode) {
        crate::agent_pages::refresh_account_status(&selected_provider_id());
    }
    added
}

pub fn rename_agent_account(account: &AccountRef, name: &str) -> bool {
    edit_account(|prefs| prefs.rename_agent_account(account.id(), name).map(|_| None))
}

pub fn set_default_agent_account(account: &AccountRef) {
    edit_account(|prefs| {
        prefs
            .set_default_agent_account(account.provider(), account.id())
            .map(|_| None)
    });
}

pub fn remove_agent_account(account: &AccountRef) {
    let demo = core().with_untracked(|s| s.demo_mode);
    if edit_account(|prefs| {
        let next = prefs.remove_agent_account_by_id(account.id())?;
        if !demo {
            prefs
                .agent_modules
                .pending_forgets
                .insert(account.id().to_owned());
        }
        Ok(Some(next.unwrap_or_default()))
    }) {
        core().update(|s| {
            s.unchecked_sign_outs.remove(account.id());
        });
        crate::agent_pages::cancel_agent_module_sign_in(account);
        crate::agent_pages::forget_agent_secrets(vec![account.clone()]);
        preferences_window().update(|window| {
            window.preferences_feedback = Some(format!("Removed {}.", account.provider().label()));
        });
    }
}

pub fn set_default_landing_view(view: DefaultLandingView) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference(
                        "default_landing_view",
                        &mut core.preferences.general.default_landing_view,
                        view,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Sets where new projects are cloned. An empty value, or the Bruk folder's own `projects/`,
/// is stored as "follow the Bruk folder" so it keeps tracking the folder chosen at setup.
pub fn set_default_projects_dir(dir: &str) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let trimmed = dir.trim();
                    let follows_home = trimmed.is_empty()
                        || core
                            .home
                            .as_ref()
                            .is_some_and(|home| expand_tilde(trimmed) == home.projects_dir());
                    let next = if follows_home {
                        String::new()
                    } else {
                        trimmed.to_owned()
                    };
                    set_preference(
                        "default_projects_dir",
                        &mut core.preferences.general.default_projects_dir,
                        next,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// The folder new projects are cloned into, shortened with `~` for display.
pub fn default_projects_dir_display() -> String {
    core().with(|s| {
        s.projects_dir()
            .map(|dir| display_with_tilde(&dir))
            .unwrap_or_default()
    })
}

/// The default projects directory, when it exists on disk (used to start folder pickers there).
pub fn default_projects_dir_path() -> Option<std::path::PathBuf> {
    core()
        .with_untracked(|s| s.projects_dir())
        .filter(|dir| dir.is_dir())
}

pub fn toggle_general_flag(flag: GeneralFlag) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    match flag {
                        GeneralFlag::ConfirmBeforeCancel => {
                            toggle_preference(
                                "confirm_before_cancel",
                                &mut core.preferences.general.confirm_before_cancel,
                            );
                        }
                        GeneralFlag::NotifyHumanGate => {
                            toggle_preference(
                                "notify_on_human_gate",
                                &mut core.preferences.general.notify_on_human_gate,
                            );
                        }
                        GeneralFlag::NotifyRunFailure => {
                            toggle_preference(
                                "notify_on_run_failure",
                                &mut core.preferences.general.notify_on_run_failure,
                            );
                        }
                        GeneralFlag::AutoCheckUpdates => {
                            toggle_preference(
                                "auto_check_updates",
                                &mut core.preferences.general.auto_check_updates,
                            );
                        }
                    }
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

#[derive(Debug, Clone, Copy)]
pub enum GeneralFlag {
    ConfirmBeforeCancel,
    NotifyHumanGate,
    NotifyRunFailure,
    AutoCheckUpdates,
}

pub fn toggle_keep_worktrees_on_failure() {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    toggle_preference(
                        "keep_worktrees_on_failure",
                        &mut core.preferences.advanced.keep_worktrees_on_failure,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Sets the SSH agent socket handed to agents. Empty clears it so agents inherit the detected one.
pub fn set_ssh_auth_sock(path: &str) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    set_preference(
                        "ssh_auth_sock",
                        &mut core.preferences.advanced.ssh_auth_sock,
                        path.trim().to_owned(),
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// The SSH agent socket Bruk inherited from its environment, if any.
pub fn detected_ssh_auth_sock() -> Option<String> {
    factory_config::detected_ssh_auth_sock()
}

pub fn step_log_retention_days(delta: i32) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let next = (core.preferences.advanced.log_retention_days as i32 + delta)
                        .clamp(7, 365) as u32;
                    set_preference(
                        "log_retention_days",
                        &mut core.preferences.advanced.log_retention_days,
                        next,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn step_artifact_retention_days(delta: i32) {
    update_artifact_retention(|policy| {
        let days = (i64::from(policy.days) + i64::from(delta)).clamp(1, 3650) as u32;
        set_preference("artifact_retention_days", &mut policy.days, days);
    });
}

pub fn toggle_keep_artifacts_forever() {
    update_artifact_retention(|policy| {
        toggle_preference("keep_artifacts_forever", &mut policy.keep_forever);
    });
}

fn update_artifact_retention(
    change: impl FnOnce(&mut factory_config::preferences::ArtifactRetention),
) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|window| {
                secrets().update(|secrets| {
                    change(&mut core.preferences.advanced.artifact_retention);
                    core.persist_preferences(window, secrets);
                })
            })
        })
    });
}

/// Moves how many subagents an agent step runs at once, by default, within
/// `1..=MAX_SUBAGENTS_AT_ONCE`.
pub fn step_max_concurrent_subagents(delta: i32) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let general = &mut core.preferences.general;
                    let next = (i64::from(general.max_concurrent_subagents) + i64::from(delta))
                        .clamp(1, i64::from(factory_config::MAX_SUBAGENTS_AT_ONCE))
                        as u32;
                    set_preference(
                        "max_concurrent_subagents",
                        &mut general.max_concurrent_subagents,
                        next,
                    );
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Moves how many steps of a run run at once in its parallel blocks' lanes, by default, within
/// `1..=MAX_PARALLEL_STEPS` (BRUK-175).
pub fn step_max_parallel_steps(delta: i32) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let general = &mut core.preferences.general;
                    let next = (i64::from(general.max_parallel_steps) + i64::from(delta))
                        .clamp(1, i64::from(factory_config::MAX_PARALLEL_STEPS))
                        as u32;
                    set_preference("max_parallel_steps", &mut general.max_parallel_steps, next);
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Restores default preferences. Outside Demo Mode, the secrets only preferences referred to
/// (command managers' auth variables) are deleted with their
/// Keychain items on a worker thread, and so are the secrets each agent's module keeps for it
/// (Claude's API key), since no agent is on the list any more: the message says what goes, as the
/// modules put it. A module that is turned off, or hasn't loaded yet, deletes what it keeps once
/// it loads, before its agents show (BRUK-157), and the message says so.
pub fn reset_preferences_to_defaults() {
    crate::telemetry::perform(crate::telemetry::Action::Reset);
    let mut unreferenced: Vec<SecretId> = Vec::new();
    let agents = crate::agent_pages::agents_to_forget();
    let later = crate::agent_pages::agents_to_forget_later();
    let accounts = core().with_untracked(|s| {
        s.preferences
            .agent_accounts()
            .into_iter()
            .filter_map(|a| AccountRef::new(&a.provider, &a.id).ok())
            .collect::<Vec<_>>()
    });
    crate::agent_pages::cancel_installs_and_sign_ins();
    let feedback = std::iter::once("Restored default settings.")
        .chain(
            agents
                .iter()
                .map(|(_, note)| note.trim())
                .filter(|note| !note.is_empty()),
        )
        .chain((!later.is_empty()).then_some(
            "Modules that are turned off, or still loading, delete what they keep for their agents once they load.",
        ))
        .collect::<Vec<_>>()
        .join(" ");
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let agent_count = core.preferences.agent_accounts().len();
                    if core.demo_mode {
                        let mut sample = AppPreferences::sample();
                        sample.demo_mode = true;
                        core.preferences = sample;
                        core.saved_real_preferences = Some(AppPreferences::empty());
                    } else {
                        let referenced = core.preferences.secrets.referenced_secret_ids();
                        // Forgets still waiting for their modules to load wait on.
                        core.preferences = core.preferences.reset_for_new_accounts();
                        core.unchecked_sign_outs.clear();
                        let still_referenced = core.preferences.secrets.referenced_secret_ids();
                        unreferenced = referenced.difference(&still_referenced).cloned().collect();
                    }
                    prefs_window.selected_provider_id =
                        default_selected_provider_id(&core.preferences);
                    prefs_window.preferences_error = None;
                    log::info!(target: "bruk::preferences", "preferences.reset_to_defaults secrets_deleted={} agents={agent_count} demo={}", unreferenced.len(), core.demo_mode);
                    prefs_window.preferences_feedback = Some(feedback.clone());
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    // Only once the preferences no longer refer to them.
    delete_secrets_in_background(unreferenced);
    crate::agent_pages::forget_agent_secrets(accounts);
    apply_appearance_settings(&AppearanceSettings::default());
    check_agents_async();
}
