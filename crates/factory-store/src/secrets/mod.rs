//! Secrets: what the Secrets pages list for the app and the active project, and the fixes the Inbox
//! offers for secret problems.

pub(crate) mod destinations;
pub(crate) mod edit;
pub use destinations::refresh_secret_destinations;
pub(crate) mod keychain;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use factory_config::{PreferencesTab, ProjectSettingsTab};
use factory_secrets::{
    EnvScope, HandledSecrets, MemoryStore, SecretFix, SecretId, SecretKind, SecretRecord,
    SecretResolver, SecretState, SecretStore, SecretsMetadataSnapshot, Sharing, StoreStatus,
};
use factory_storage::ProjectDatabase;
use nsh_core::prelude::*;

use crate::preferences::open_preferences_tab;
use crate::project_settings::{open_project_settings_tab, project_settings};
use crate::state::{Core, core};
use crate::work_queue::resume_queued_work_for_project;

/// The secrets, the stores and resolver that hold them, and the Secrets pages' messages.
#[derive(Clone)]
pub(crate) struct Secrets {
    pub(crate) secret_store: Arc<dyn SecretStore>,
    pub(crate) secret_resolver: Arc<SecretResolver>,
    pub(crate) secrets: Vec<SecretRecord>,
    pub(crate) secrets_store_status: StoreStatus,
    pub(crate) db_path_change_pending: Option<(std::path::PathBuf, std::path::PathBuf)>,
    pub(crate) secrets_feedback: Option<String>,
    pub(crate) secrets_error: Option<String>,
    pub(crate) inventory: Vec<(String, String)>,
    pub(crate) destinations: Vec<factory_secrets::Destination>,
    pub(crate) discovery: uuid::Uuid,
    /// Suppress duplicate saves across views while a worker owns the operation.
    pub(crate) secret_saves: BTreeSet<String>,
    pub(crate) secrets_prefill_name: Option<String>,
    pub(crate) secrets_prefill_scope: Option<EnvScope>,
}

impl Default for Secrets {
    /// No secrets, in a store of their own that never reaches the Keychain, until a Bruk folder
    /// is opened.
    fn default() -> Self {
        let secret_store: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        Self {
            secret_resolver: Arc::new(SecretResolver::new(
                Arc::clone(&secret_store),
                SecretsMetadataSnapshot::default(),
            )),
            secrets_store_status: secret_store.status(),
            secret_store,
            secrets: Vec::new(),
            db_path_change_pending: None,
            secrets_feedback: None,
            secrets_error: None,
            inventory: Vec::new(),
            destinations: Vec::new(),
            discovery: uuid::Uuid::new_v4(),
            secret_saves: BTreeSet::new(),
            secrets_prefill_name: None,
            secrets_prefill_scope: None,
        }
    }
}

/// The signal that holds [`Secrets`]: what reads it draws again when it changes, and only then.
pub(crate) fn secrets() -> Signal<Secrets> {
    global::<Secrets>()
}

/// The app secrets this Bruk has read since it started, kept apart from [`Secrets`], which each
/// Bruk folder opened replaces.
#[derive(Clone, Default)]
struct HandledSecretsSlot(Arc<HandledSecrets>);

/// The app secrets this Bruk has read since it started: every Bruk folder's resolver adds what
/// it reads (BRUK-145), and the module host removes each from what modules say, so a value read
/// under one folder, or before a secret changed or went, stays removed until Bruk quits. Read on
/// the UI thread; outside the UI (a unit test of the state), each call has a list of its own.
pub(crate) fn handled_secrets() -> Arc<HandledSecrets> {
    try_global::<HandledSecretsSlot>().map_or_else(HandledSecrets::new, |slot| {
        slot.with_untracked(|slot| Arc::clone(&slot.0))
    })
}

/// Keep the previous records or resolver snapshot independently if a read fails.
pub(crate) fn read_metadata(
    db: &ProjectDatabase,
    preferences: &factory_config::AppPreferences,
) -> (Option<Vec<SecretRecord>>, Option<SecretsMetadataSnapshot>) {
    let records = db.list_secrets().inspect_err(|err| {
        log::warn!(target: "bruk::secrets", "secrets.snapshot_refresh_failed op=list_secrets err={}", err.diagnostic());
    }).ok();
    let snapshot = db.build_secrets_metadata_snapshot(preferences).inspect_err(|err| {
        log::warn!(target: "bruk::secrets", "secrets.snapshot_refresh_failed op=build_snapshot err={}", err.diagnostic());
    }).ok();
    (records, snapshot)
}

impl Secrets {
    pub(crate) fn flush_secret_resolver_updates(&mut self, core: &Core) {
        let last_used = self.secret_resolver.drain_last_used_updates();
        let needs_value = self.secret_resolver.drain_needs_value_downgrades();
        if last_used.is_empty() && needs_value.is_empty() {
            return;
        }
        if !core.demo_mode
            && let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock().inspect_err(|err| {
                log::warn!(target: "bruk::secrets", "secrets.snapshot_refresh_failed err={err}");
            })
        {
            save_secret_resolver_updates(&db, &last_used, &needs_value);
            let (records, snapshot) = read_metadata(&db, &core.preferences);
            if let Some(records) = records {
                self.secrets = records;
            }
            if let Some(snapshot) = snapshot {
                self.secret_resolver.update_snapshot(snapshot);
            }
        }
    }

    pub(crate) fn refresh_secrets_state(&mut self, core: &Core) {
        self.secrets_store_status = self.secret_store.status();
        if core.demo_mode {
            return;
        }
        let last_used = self.secret_resolver.drain_last_used_updates();
        let needs_value = self.secret_resolver.drain_needs_value_downgrades();
        if let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock().inspect_err(|err| {
                log::warn!(target: "bruk::secrets", "secrets.snapshot_refresh_failed err={err}");
            })
        {
            save_secret_resolver_updates(&db, &last_used, &needs_value);
            let (records, snapshot) = read_metadata(&db, &core.preferences);
            if let Some(records) = records {
                self.secrets = records;
            }
            if let Some(snapshot) = snapshot {
                self.secret_resolver.update_snapshot(snapshot);
            }
        }
    }
}

/// Saves when secrets were last used and which ones need a value again, as the resolver
/// gathered them. What fails to save is logged and dropped; a later use records it again.
fn save_secret_resolver_updates(
    db: &ProjectDatabase,
    last_used: &BTreeMap<SecretId, i64>,
    needs_value: &[(SecretId, u64)],
) {
    if let Err(err) = db.flush_secret_last_used(last_used) {
        log::warn!(
            target: "bruk::storage",
            "db.save_secret_last_used_failed count={} err={err}",
            last_used.len()
        );
    }
    if let Err(err) = db.mark_missing_keychain_items(needs_value) {
        log::warn!(
            target: "bruk::storage",
            "db.mark_missing_keychain_items_failed count={} err={err}",
            needs_value.len()
        );
    }
}

/// Summary of an inherited App secret as seen from the active project.
#[derive(Debug, Clone)]
pub struct InheritedAppSecretView {
    pub record: SecretRecord,
    pub excluded: bool,
    pub overridden: bool,
}

/// Summary of a `${VAR}` required by any MCP server in the active project.
#[derive(Debug, Clone)]
pub struct NeededMcpVarView {
    pub name: String,
    pub servers: Vec<String>,
    pub status: NeededMcpVarStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeededMcpVarStatus {
    ProjectSecret {
        source_label: String,
        needs_value: bool,
    },
    AppSecret {
        source_label: String,
        needs_value: bool,
    },
    /// A project or app secret saved as "MCP servers only", which Bruk no longer delivers.
    NotDeliveredSecret {
        secret_id: SecretId,
    },
    PlainVar,
    ExcludedAppSecret,
    Missing,
}

/// The OS can still be available for module-private credentials while the user has
/// turned off its public provider. Checking registration never calls the provider.
pub fn keychain_provider_enabled() -> bool {
    secrets().with(|s| {
        s.secret_resolver
            .provider(factory_secrets::KEYCHAIN_MODULE)
            .is_ok()
    })
}

pub fn secrets_store_status() -> StoreStatus {
    if !keychain_provider_enabled() {
        return StoreStatus::Unavailable("Enable Keychain in Settings › Modules.".into());
    }
    secrets().with(|s| s.secrets_store_status.clone())
}

pub fn secrets_feedback() -> Option<String> {
    secrets().with(|s| s.secrets_feedback.clone())
}

pub fn secrets_error() -> Option<String> {
    secrets().with(|s| s.secrets_error.clone())
}

pub fn clear_secrets_messages() {
    secrets().update(|s| {
        s.secrets_feedback = None;
        s.secrets_error = None;
    });
}

pub fn db_path_change_pending() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    secrets().with(|s| s.db_path_change_pending.clone())
}

pub fn take_secrets_prefill() -> (Option<String>, Option<EnvScope>) {
    let mut out = (None, None);
    secrets().update(|s| {
        out = (
            s.secrets_prefill_name.take(),
            s.secrets_prefill_scope.take(),
        );
    });
    out
}

pub fn app_env_secrets() -> Vec<SecretRecord> {
    secrets().with(|s| {
        s.secrets
            .iter()
            .filter(|r| {
                matches!(
                    r.kind,
                    SecretKind::Env {
                        scope: EnvScope::App { .. },
                        ..
                    }
                )
            })
            .cloned()
            .collect()
    })
}

/// The credentials people added in Settings › Secrets, of every kind: GitHub tokens first, then
/// API keys and the others, each kind by name.
pub fn credentials() -> Vec<SecretRecord> {
    secrets().with(|s| {
        let mut credentials: Vec<SecretRecord> = s
            .secrets
            .iter()
            .filter(|r| r.credential_kind().is_some())
            .cloned()
            .collect();
        credentials.sort_by_cached_key(|r| (r.credential_kind(), r.name.to_lowercase()));
        credentials
    })
}

/// The credentials of the GitHub token kind, which a project can sign in to GitHub with.
pub fn github_token_credentials() -> Vec<SecretRecord> {
    secrets().with(|s| {
        s.secrets
            .iter()
            .filter(|r| r.is_github_token() && r.pending.is_none())
            .cloned()
            .collect()
    })
}

/// Show the live binding label and credential name without reading the token.
pub fn active_project_github_sign_in() -> (String, Option<SecretRecord>) {
    project_settings().with(|settings_state| {
        core().with(|core| {
            secrets().with(|secrets| {
                let settings = settings_state.active_project_settings_clone(core);
                let token = settings
                    .github_pat_id
                    .as_deref()
                    .and_then(|id| {
                        secrets
                            .secrets
                            .iter()
                            .find(|r| r.id == id && r.is_github_token())
                    })
                    .cloned();
                let summary = match &token {
                    Some(token) => settings.sign_in_summary_with_pat(Some(&format!(
                        "{} ({})",
                        token.name,
                        token.display_label()
                    ))),
                    None if core.demo_mode => settings.sign_in_summary_with_pat(Some("Demo Mode")),
                    None => settings.sign_in_summary(),
                };
                (summary, token)
            })
        })
    })
}

/// The projects signed in to GitHub with the token `secret_id`.
pub fn projects_using_github_token(secret_id: &str) -> Vec<String> {
    project_settings().with(|s| {
        s.project_settings
            .values()
            .filter(|ps| {
                ps.github_auth_mode == factory_types::IssueSourceAuthMode::PersonalToken
                    && ps.github_pat_id.as_deref() == Some(secret_id)
            })
            .map(|ps| ps.project_name.clone())
            .collect()
    })
}

pub fn active_project_env_secrets() -> Vec<SecretRecord> {
    core().with(|core| {
        secrets().with(|secrets| {
            let pname = core.selected_project_name();
            let Some(pid) = core.project_id_by_name(&pname) else {
                return Vec::new();
            };
            secrets
                .secrets
                .iter()
                .filter(|r| {
                    matches!(
                        r.kind,
                        SecretKind::Env {
                            scope: EnvScope::Project(id),
                            ..
                        } if id == pid
                    )
                })
                .cloned()
                .collect()
        })
    })
}

pub fn active_project_inherited_app_secrets() -> Vec<InheritedAppSecretView> {
    core().with(|core| {
        project_settings().with(|settings_state| {
            secrets().with(|secrets| {
                let pname = core.selected_project_name();
                let Some(pid) = core.project_id_by_name(&pname) else {
                    return Vec::new();
                };
                let settings = settings_state.project_settings.get(&pname);
                let excluded_ids = settings
                    .map(|ps| ps.excluded_app_secrets.clone())
                    .unwrap_or_default();
                let project_secret_names: BTreeSet<String> = secrets
                    .secrets
                    .iter()
                    .filter(|r| {
                        matches!(
                            r.kind,
                            SecretKind::Env {
                                scope: EnvScope::Project(id),
                                ..
                            } if id == pid
                        )
                    })
                    .map(|r| r.name.to_ascii_uppercase())
                    .collect();

                secrets
                    .secrets
                    .iter()
                    .filter_map(|r| match &r.kind {
                        SecretKind::Env {
                            scope: EnvScope::App { shared_with },
                            ..
                        } if shared_with.includes_project(pid) => Some(InheritedAppSecretView {
                            record: r.clone(),
                            excluded: excluded_ids.contains(&r.id),
                            overridden: project_secret_names.contains(&r.name.to_ascii_uppercase()),
                        }),
                        _ => None,
                    })
                    .collect()
            })
        })
    })
}

/// Returns `${VAR}` names needed by any MCP server in the active project and their resolution status.
pub fn active_project_needed_mcp_vars() -> Vec<NeededMcpVarView> {
    core().with(|core| {
        project_settings().with(|settings_state| {
            secrets().with(|secrets| {
                let pname = core.selected_project_name();
                let pid = core.project_id_by_name(&pname);
                let settings = settings_state.project_settings.get(&pname);
                let project_root = core.project_root_by_name(&pname);
                let mut by_var: BTreeMap<String, Vec<String>> = BTreeMap::new();
                if let Some(root) = project_root
                    && let Some(config) = factory_config::mcp::load_project_mcp(&root).config()
                {
                    for server in &config.servers {
                        if !server.disabled {
                            for var in server.env_references() {
                                by_var.entry(var).or_default().push(server.name.clone());
                            }
                        }
                    }
                }

                let excluded_ids = settings
                    .map(|ps| ps.excluded_app_secrets.clone())
                    .unwrap_or_default();
                let plain_names: BTreeSet<String> = settings
                    .map(|ps| {
                        ps.env_vars
                            .iter()
                            .filter(|v| !v.is_secret && !v.key.trim().is_empty())
                            .map(|v| v.key.clone())
                            .collect()
                    })
                    .unwrap_or_default();

                by_var
                    .into_iter()
                    .map(|(name, mut servers)| {
                        servers.sort();
                        servers.dedup();
                        let status = if let Some(pid) = pid
                            && let Some(rec) = secrets.secrets.iter().find(|r| {
                                matches!(
                                    r.kind,
                                    SecretKind::Env {
                                        scope: EnvScope::Project(id),
                                        ..
                                    } if id == pid
                                ) && r.name.eq_ignore_ascii_case(&name)
                            }) {
                            if rec.is_not_delivered() {
                                NeededMcpVarStatus::NotDeliveredSecret {
                                    secret_id: rec.id.clone(),
                                }
                            } else {
                                NeededMcpVarStatus::ProjectSecret {
                                    source_label: rec.binding.store_label.clone(),
                                    needs_value: rec.state == SecretState::NeedsValue,
                                }
                            }
                        } else if let Some(pid) = pid
                            && let Some(rec) = secrets.secrets.iter().find(|r| {
                                matches!(
                                    &r.kind,
                                    SecretKind::Env {
                                        scope: EnvScope::App { shared_with },
                                        ..
                                    } if shared_with.includes_project(pid)
                                ) && r.name.eq_ignore_ascii_case(&name)
                            })
                        {
                            if excluded_ids.contains(&rec.id) {
                                NeededMcpVarStatus::ExcludedAppSecret
                            } else if rec.is_not_delivered() {
                                NeededMcpVarStatus::NotDeliveredSecret {
                                    secret_id: rec.id.clone(),
                                }
                            } else {
                                NeededMcpVarStatus::AppSecret {
                                    source_label: rec.binding.store_label.clone(),
                                    needs_value: rec.state == SecretState::NeedsValue,
                                }
                            }
                        } else if plain_names.contains(&name) {
                            NeededMcpVarStatus::PlainVar
                        } else {
                            NeededMcpVarStatus::Missing
                        };
                        NeededMcpVarView {
                            name,
                            servers,
                            status,
                        }
                    })
                    .collect()
            })
        })
    })
}

/// Checks if a `${VAR}` referenced by a project MCP server currently resolves to an inherited App secret.
pub fn var_resolves_to_inherited_app_secret(var_name: &str) -> bool {
    core().with(|core| {
        project_settings().with(|settings| {
            secrets().with(|secrets| {
                let pname = core.selected_project_name();
                let Some(pid) = core.project_id_by_name(&pname) else {
                    return false;
                };
                let has_proj = secrets.secrets.iter().any(|r| {
                    matches!(
                        r.kind,
                        SecretKind::Env {
                            scope: EnvScope::Project(id),
                            ..
                        } if id == pid
                    ) && r.name.eq_ignore_ascii_case(var_name)
                });
                if has_proj {
                    return false;
                }
                let excluded = settings
                    .project_settings
                    .get(&pname)
                    .map(|ps| ps.excluded_app_secrets.clone())
                    .unwrap_or_default();
                secrets.secrets.iter().any(|r| {
                    matches!(
                        &r.kind,
                        SecretKind::Env {
                            scope: EnvScope::App { shared_with },
                            ..
                        } if shared_with.includes_project(pid)
                    ) && !excluded.contains(&r.id)
                        && r.name.eq_ignore_ascii_case(var_name)
                })
            })
        })
    })
}

/// Dispatches a `SecretFix` action from Inbox items or inline run/chat banners.
pub fn apply_secret_fix(project_name: Option<&str>, fix: &SecretFix) {
    if let Some(name) = project_name {
        if crate::projects::redirect_archived_project(name) {
            return;
        }
        core().update(|s| {
            if let Some(project) = s.factory.projects().iter().find(|p| p.name == name) {
                s.selected_project = Some(project.id);
            }
        });
    }
    match fix {
        SecretFix::AddSecret { name, project_id } => {
            secrets().update(|s| {
                s.secrets_prefill_name = Some(name.clone());
                s.secrets_prefill_scope = Some(match project_id {
                    Some(pid) => EnvScope::Project(*pid),
                    None => EnvScope::App {
                        shared_with: Sharing::AllProjects,
                    },
                });
            });
            if project_id.is_some() {
                open_project_settings_tab(ProjectSettingsTab::Environment);
                project_settings().update(|s| {
                    s.project_settings_feedback = Some(format!(
                        "Add secret '{name}' below so agents and MCP servers can use it."
                    ));
                });
            } else {
                open_preferences_tab(PreferencesTab::Secrets);
                secrets().update(|s| {
                    s.secrets_feedback = Some(format!("Add app secret '{name}' below."));
                });
            }
        }
        SecretFix::EditSecret(secret_id) => {
            let scope_project = secrets().with_untracked(|s| {
                s.secrets
                    .iter()
                    .find(|r| r.id == *secret_id)
                    .and_then(|r| r.project_id())
            });
            if let Some(pid) = scope_project {
                if let Some(name) =
                    core().with_untracked(|c| c.archived_projects.get(&pid).map(|p| p.name.clone()))
                {
                    crate::projects::redirect_archived_project(&name);
                    return;
                }
                core().update(|s| s.selected_project = Some(pid));
                open_project_settings_tab(ProjectSettingsTab::Environment);
            } else {
                open_preferences_tab(PreferencesTab::Secrets);
            }
        }
        SecretFix::OpenProviderSettings(module) => {
            destinations::open_secret_provider(module);
        }
        SecretFix::OpenSecretsSettings => {
            open_preferences_tab(PreferencesTab::Secrets);
        }
        SecretFix::ResumeQueuedWork { project_id } => {
            resume_queued_work_for_project(*project_id);
        }
        SecretFix::None => {}
    }
}
