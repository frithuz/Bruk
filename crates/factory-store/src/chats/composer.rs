//! The chat composer: the agent, model, effort, sandbox and workspace the next new chat uses.

use factory_chat::ChatWorkspace;
use factory_config::{AgentAccount, ProjectSettings};
use factory_module_api::settings::SelectChoice;
use factory_types::{AgentProviderId, ProjectSandboxMode, ProviderLabel};
use factory_workflows::BrukCatalog;
use nsh_core::prelude::*;

use crate::chats::access::{ChatLock, FrozenChat};
use crate::chats::{Chats, chats};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::state::{Core, core};
use crate::workflows_overview::workflows;

impl ProjectSettingsState {
    pub(super) fn selected_project_settings(&self, core: &Core) -> Option<&ProjectSettings> {
        let project = core
            .selected_project
            .and_then(|pid| core.factory.project(pid))?;
        self.project_settings.get(&project.name)
    }
}

impl Core {
    /// A provider can be picked unless a chat with its default model would already be locked.
    /// In particular, an unknown sign-in or a failed check leaves it available (BRUK-265).
    fn chat_provider_allowed(&self, provider: &AgentProviderId) -> bool {
        self.preferences.agent_accounts().into_iter().any(|a| {
            &a.provider == provider && self.account_lock(provider, &a.id, None, true).is_none()
        })
    }

    /// The agents a new chat can pick, in Settings' order.
    fn chat_providers(&self) -> impl Iterator<Item = &AgentProviderId> {
        let mut seen = std::collections::BTreeSet::new();
        self.preferences
            .agent_accounts()
            .into_iter()
            .map(|account| &account.provider)
            .filter(move |provider| seen.insert(*provider) && self.chat_provider_allowed(provider))
    }

    /// The last pick (the original chat's provider for Start Fresh), then the project default,
    /// then the first available agent in Settings.
    pub(super) fn runnable_chat_provider(
        &self,
        settings: Option<&ProjectSettings>,
        preferred: Option<&AgentProviderId>,
    ) -> Option<AgentProviderId> {
        preferred
            .into_iter()
            .chain(settings.map(|settings| &settings.default_provider))
            .find(|provider| self.chat_provider_allowed(provider))
            .or_else(|| self.chat_providers().next())
            .cloned()
    }

    /// Called when there is no runnable provider. Keep each reason with its own fix, except
    /// when a single trip to Settings › Modules lets the user turn any of them back on.
    pub(super) fn unavailable_chat_agents(&self) -> NoChatAgent {
        let mut locks = Vec::new();
        let mut off = Vec::new();
        for account in self.preferences.agent_accounts() {
            if let Some(lock) = self.account_lock(&account.provider, &account.id, None, true) {
                if matches!(lock, ChatLock::Frozen(FrozenChat::ModuleOff { .. })) {
                    off.push(account.provider.clone());
                }
                locks.push(lock);
            }
        }
        if locks.is_empty() {
            NoChatAgent::NoneAdded
        } else if off.len() == locks.len() {
            let mut seen = std::collections::BTreeSet::new();
            off.retain(|provider| seen.insert(provider.clone()));
            NoChatAgent::ModulesOff(off)
        } else {
            NoChatAgent::Unavailable(locks)
        }
    }
}

/// Why a new chat has no agent to pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoChatAgent {
    /// No agent is added in Settings › Providers.
    NoneAdded,
    /// The agents added, every one of them with its module turned off in Settings › Modules.
    ModulesOff(Vec<AgentProviderId>),
    /// Why each added provider is unavailable, in Settings' order.
    Unavailable(Vec<ChatLock>),
}

impl NoChatAgent {
    /// What to do to start a chat, as the new chat and its composer say it: `"Turn on Claude's
    /// module in Settings › Modules to start a chat."`.
    pub fn message(&self) -> String {
        match self {
            Self::NoneAdded => {
                "Add an agent in Settings \u{203a} Providers to start a chat.".to_owned()
            }
            Self::ModulesOff(agents) => {
                let modules: Vec<String> = agents
                    .iter()
                    .map(|agent| format!("{}'s", agent.label()))
                    .collect();
                let modules = match modules.split_last() {
                    None => "an agent's".to_owned(),
                    Some((last, [])) => last.clone(),
                    Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
                };
                format!("Turn on {modules} module in Settings \u{203a} Modules to start a chat.")
            }
            Self::Unavailable(locks) => match locks.as_slice() {
                [lock] => lock.new_chat_message(),
                _ => "Set up one of the providers above to start a chat.".to_owned(),
            },
        }
    }
}

impl Chats {
    /// The agent the next new chat uses, if any.
    pub(crate) fn resolved_chat_new_provider(
        &self,
        core: &Core,
        settings_state: &ProjectSettingsState,
    ) -> Option<AgentProviderId> {
        // Keep a manual choice even if the login was just revoked. Sending must then explain
        // the problem, never move the draft to a different account.
        if (self.chat_new_account.is_some() || self.chat_new_agent.is_some())
            && let Some(provider) = &self.chat_new_provider
        {
            return Some(provider.clone());
        }
        let settings = settings_state.selected_project_settings(core);
        if self.chat_new_provider.is_none()
            && let Some(s) = settings
            && s.account_defaults.contains_key(&s.default_provider)
        {
            return Some(s.default_provider.clone());
        }
        core.runnable_chat_provider(settings, self.chat_new_provider.as_ref())
    }

    pub(super) fn new_account_id(
        &self,
        core: &Core,
        state: &ProjectSettingsState,
        provider: &AgentProviderId,
    ) -> Option<String> {
        crate::accounts::selection(
            &core.preferences,
            state.selected_project_settings(core),
            provider,
            self.chat_new_account.as_deref(),
            None,
        )
        .0
    }

    pub(super) fn new_account<'a>(
        &self,
        core: &'a Core,
        state: &ProjectSettingsState,
    ) -> Option<&'a factory_config::AgentAccount> {
        let provider = self.resolved_chat_new_provider(core, state)?;
        let id = self.new_account_id(core, state, &provider)?;
        core.preferences.agent_account(&id).filter(|a| {
            a.provider == provider
                && state
                    .selected_project_settings(core)
                    .is_none_or(|s| s.account_allowed(&provider, &id))
        })
    }

    pub(crate) fn resolved_chat_new_sandbox(
        &self,
        core: &Core,
        settings_state: &ProjectSettingsState,
    ) -> ProjectSandboxMode {
        self.chat_new_sandbox
            .or_else(|| {
                settings_state
                    .selected_project_settings(core)
                    .map(|settings| settings.sandbox_mode)
            })
            .unwrap_or_default()
    }
}

impl Core {
    /// The effort levels `provider`'s module listed at its last check, as the agent's sessions
    /// offer them.
    fn effort_levels(&self, provider: &AgentProviderId) -> &[SelectChoice] {
        self.preferences
            .agent_account_for(provider)
            .map(|account| account.available_efforts.as_slice())
            .unwrap_or_default()
    }
}

impl Chats {
    /// The picked effort, while the new chat's agent offers it.
    pub(crate) fn resolved_chat_new_effort(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
    ) -> Option<String> {
        let levels = &self.new_account(core, settings)?.available_efforts;
        self.chat_new_effort
            .clone()
            .filter(|e| levels.iter().any(|level| level.value == *e))
    }

    /// Effort levels the next new chat's agent offers, as `(value, name)` in its settings page's
    /// order. Its own `default` level isn't listed: the picker's Default stands for it.
    pub(crate) fn chat_effort_options(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
    ) -> Vec<(String, String)> {
        self.new_account(core, settings)
            .map(effort_choices)
            .unwrap_or_default()
    }
}

impl Core {
    /// How `level` reads for `provider`: the name its settings page gives it, or the level
    /// itself tidied up.
    pub(crate) fn effort_label(&self, provider: &AgentProviderId, level: &str) -> String {
        self.effort_levels(provider)
            .iter()
            .find(|choice| choice.value == level)
            .map_or_else(|| tidy_effort_level(level), effort_name)
    }
}

/// A model picked for the next new chat, with the agent it was picked for: only that agent gets
/// it (BRUK-103).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PickedModel {
    pub(crate) provider: AgentProviderId,
    pub(crate) model: String,
}

impl Chats {
    /// The picked model, while the next new chat's agent is the one it was picked for. A model
    /// picked before that agent's module listed its models counts too.
    pub(crate) fn resolved_chat_new_model(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
    ) -> Option<String> {
        let picked = self.chat_new_model.as_ref()?;
        (picked.provider == self.resolved_chat_new_provider(core, settings)?)
            .then(|| picked.model.clone())
    }

    /// Picks `model` for the next new chat, for the agent it uses now; `None` (or a blank one)
    /// goes back to Default.
    pub(crate) fn choose_chat_new_model(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        model: Option<String>,
    ) {
        self.chat_new_model = model.filter(|m| !m.trim().is_empty()).and_then(|model| {
            let provider = self.resolved_chat_new_provider(core, settings)?;
            Some(PickedModel { provider, model })
        });
    }

    /// Drops the model if the provider changed or disappeared, even when no replacement is
    /// available. The model stays at Default if the provider comes back.
    pub(crate) fn drop_chat_new_model_of_another_agent(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
    ) -> bool {
        if self.chat_new_model.is_none() || self.resolved_chat_new_model(core, settings).is_some() {
            return false;
        }
        if let Some(picked) = self.chat_new_model.take() {
            let provider = self.resolved_chat_new_provider(core, settings);
            log::info!(
                target: "bruk::chat",
                "chat.new_model_dropped model={} picked_for={} provider={}",
                picked.model,
                picked.provider.label(),
                provider.as_ref().map_or_else(|| "none".to_owned(), ProviderLabel::label)
            );
        }
        true
    }

    /// Sets the provider for the next new chat; a model or effort picked for another provider
    /// is dropped.
    pub(crate) fn choose_chat_new_provider(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        provider: AgentProviderId,
    ) {
        if self.resolved_chat_new_provider(core, settings).as_ref() != Some(&provider) {
            self.chat_new_account = None;
            self.chat_new_model = None;
            self.chat_new_effort = None;
        }
        // Choosing a provider explicitly also confirms its displayed
        // account. Losing that login must not redirect a waiting draft.
        if self.chat_new_account.is_none() {
            self.chat_new_account = self.new_account_id(core, settings, &provider);
        }
        self.chat_new_provider = Some(provider);
    }

    pub(crate) fn reset_chat_composer(&mut self) {
        self.chat_new_provider = None;
        self.chat_new_account = None;
        self.chat_new_agent = None;
        self.chat_new_model = None;
        self.chat_new_effort = None;
        self.chat_new_sandbox = None;
        self.chat_new_workspace = None;
        self.chat_refused_send = None;
    }
}

impl Core {
    /// Whether the selected project can give a chat its own worktree (it is a git checkout).
    fn chat_worktree_available(&self) -> bool {
        self.selected_project
            .and_then(|pid| self.factory.project(pid))
            .is_some_and(|project| project.root_path.join(".git").exists())
    }
}

impl Chats {
    pub(crate) fn resolved_chat_new_workspace(&self, core: &Core) -> ChatWorkspace {
        match self.chat_new_workspace {
            Some(ChatWorkspace::Worktree) if core.chat_worktree_available() => {
                ChatWorkspace::Worktree
            }
            _ => ChatWorkspace::Checkout,
        }
    }
}

/// Providers a new chat can talk to, in Settings' order. Follows modules and agent checks.
pub fn chat_provider_options() -> Vec<AgentProviderId> {
    core().with(|core| core.chat_providers().cloned().collect())
}

/// Why a new chat has no agent to pick, when `chat_provider_options` is empty.
pub fn chat_no_agent() -> Option<NoChatAgent> {
    core().with(|core| {
        core.chat_providers()
            .next()
            .is_none()
            .then(|| core.unavailable_chat_agents())
    })
}

/// The selected project's agents as `(reference, name)`. An agent a module adds carries the
/// module's badge (`"Security reviewer (Module · Review Kit)"`).
pub fn chat_agent_options() -> Vec<(String, String)> {
    let agents = |catalog: &BrukCatalog| -> Vec<(String, String)> {
        catalog
            .effective_agents()
            .into_iter()
            .map(|agent| {
                let name = if agent.origin.is_installed_module() {
                    format!("{} ({})", agent.name, agent.origin.badge_label())
                } else {
                    agent.name.clone()
                };
                (agent.id.clone(), name)
            })
            .collect()
    };
    core().with(|core| {
        workflows().with(
            |workflows| match workflows.catalogs.get(&core.selected_project_name()) {
                Some(catalog) => agents(catalog),
                None => agents(&crate::host::builtin_catalog()),
            },
        )
    })
}

pub fn chat_new_provider() -> Option<AgentProviderId> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.resolved_chat_new_provider(core, settings))
        })
    })
}

pub fn set_chat_new_provider(provider: AgentProviderId) {
    batch(|| {
        core().with_untracked(|core| {
            chats().update(|chats| {
                project_settings().with_untracked(|settings| {
                    chats.choose_chat_new_provider(core, settings, provider)
                })
            })
        })
    });
}

/// The selected provider's permitted accounts. A missing selection remains visible in the
/// trigger until the operator chooses another account.
pub fn chat_account_options() -> Vec<(String, String)> {
    core().with(|core| {
        project_settings().with(|state| {
            chats().with(|chats| {
                let Some(provider) = chats.resolved_chat_new_provider(core, state) else {
                    return Vec::new();
                };
                core.preferences
                    .agent_accounts()
                    .into_iter()
                    .filter(|a| {
                        a.provider == provider
                            && state
                                .selected_project_settings(core)
                                .is_none_or(|s| s.account_allowed(&provider, &a.id))
                    })
                    .map(|a| {
                        let suffix = if core.account_lock(&provider, &a.id, None, true).is_some() {
                            " · needs attention"
                        } else {
                            ""
                        };
                        (a.id.clone(), format!("{}{suffix}", a.display_name))
                    })
                    .collect()
            })
        })
    })
}

pub fn chat_new_account() -> Option<String> {
    core().with(|core| {
        project_settings().with(|state| {
            chats().with(|chats| {
                let provider = chats.resolved_chat_new_provider(core, state)?;
                chats.new_account_id(core, state, &provider)
            })
        })
    })
}

pub fn set_chat_new_account(id: &str) {
    if !chat_account_options()
        .iter()
        .any(|(account, _)| account == id)
    {
        return;
    }
    let Some(provider) = chat_new_provider() else {
        return;
    };
    chats().update(|chats| {
        chats.chat_new_provider = Some(provider);
        chats.chat_new_account = Some(id.to_owned());
        chats.chat_new_model = None;
        chats.chat_new_effort = None;
    });
}

/// Models the next new chat's provider offers, as `(value, name)`: the ones its module listed at
/// its last check.
pub fn chat_model_options() -> Vec<(String, String)> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| {
                chats
                    .new_account(core, settings)
                    .map(model_choices)
                    .unwrap_or_default()
            })
        })
    })
}

fn model_choices(account: &AgentAccount) -> Vec<(String, String)> {
    account
        .available_models
        .iter()
        .map(|model| {
            let name = match model.display_name.trim() {
                "" => model.value.clone(),
                _ => model.display_name.clone(),
            };
            (model.value.clone(), name)
        })
        .collect()
}

fn effort_choices(account: &AgentAccount) -> Vec<(String, String)> {
    account
        .available_efforts
        .iter()
        .filter(|level| level.value != AGENT_DEFAULT_EFFORT)
        .map(|level| (level.value.clone(), effort_name(level)))
        .collect()
}

/// The models `provider` listed at its last check, as `(value, name)`. None before it's set up.
pub fn provider_model_options(provider: &AgentProviderId) -> Vec<(String, String)> {
    core().with(|core| {
        core.preferences
            .agent_account_for(provider)
            .map(model_choices)
            .unwrap_or_default()
    })
}

/// The effort levels `provider` listed at its last check, as `(value, name)` in its order.
pub fn provider_effort_options(provider: &AgentProviderId) -> Vec<(String, String)> {
    core().with(|core| {
        core.preferences
            .agent_account_for(provider)
            .map(effort_choices)
            .unwrap_or_default()
    })
}

/// What the next new chat uses when no model is picked: its agent's model, the project's
/// override, or the one the agent's module is set to.
pub fn chat_default_model_label() -> String {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings_state| {
                workflows().with(|workflows| {
                    let agent_model = chats
                        .chat_new_agent
                        .as_deref()
                        .and_then(|r| workflows.active_catalog_clone(core).resolve_agent(r).ok())
                        .and_then(|a| a.model)
                        .filter(|m| !m.trim().is_empty());
                    let project_model = settings_state
                        .selected_project_settings(core)
                        .map(|settings| settings.model_override.trim().to_owned())
                        .filter(|m| !m.is_empty());
                    agent_model
                        .or(project_model)
                        .unwrap_or_else(|| "provider default".to_owned())
                })
            })
        })
    })
}

/// The model picked for the next new chat, while its agent is the one it was picked for; `None`
/// is Default.
pub fn chat_new_model() -> Option<String> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.resolved_chat_new_model(core, settings))
        })
    })
}

/// Picks the model for the next new chat, for the agent it uses now; `None` is Default.
pub fn set_chat_new_model(model: Option<String>) {
    batch(|| {
        core().with_untracked(|core| {
            project_settings().with_untracked(|settings| {
                chats().update(|chats| chats.choose_chat_new_model(core, settings, model))
            })
        })
    });
}

/// Resets the model when a provider check, module, account or project change switches the
/// new chat's provider or leaves it without one (BRUK-103, BRUK-265). Call once in the window.
pub fn watch_chat_new_model_agent() {
    effect(move || {
        let stale = core().with(|core| {
            chats().with(|chats| {
                project_settings().with(|settings| {
                    chats.chat_new_model.is_some()
                        && chats.resolved_chat_new_model(core, settings).is_none()
                })
            })
        });
        if !stale {
            return;
        }
        untracked(|| {
            batch(|| {
                core().with_untracked(|core| {
                    project_settings().with_untracked(|settings| {
                        chats().update(|chats| {
                            chats.drop_chat_new_model_of_another_agent(core, settings);
                        })
                    })
                })
            })
        });
    });
}

/// Effort levels the next new chat's agent offers, as `(value, name)`: the ones its module listed
/// at its last check, in the agent's order.
pub fn chat_effort_options() -> Vec<(String, String)> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.chat_effort_options(core, settings))
        })
    })
}

/// How an effort level reads for `provider`: the name its settings page gives it (`"Extra
/// high"`), or the level itself tidied up when the page doesn't list it or names it by its value.
pub fn account_effort_label(id: &str, level: &str) -> String {
    core().with(|s| {
        s.preferences
            .agent_account(id)
            .and_then(|a| {
                a.available_efforts
                    .iter()
                    .find(|choice| choice.value == level)
            })
            .map_or_else(|| tidy_effort_level(level), effort_name)
    })
}

pub fn retry_new_chat_account(provider: &AgentProviderId) {
    if let Some(id) = chat_new_account()
        && crate::preferences()
            .agent_account(&id)
            .is_some_and(|a| &a.provider == provider)
    {
        crate::agent_pages::settle_kept_account_sign_out(&id);
    } else {
        crate::agent_pages::try_agent_again(provider);
    }
}

pub fn effort_label(provider: &AgentProviderId, level: &str) -> String {
    core().with(|s| s.effort_label(provider, level))
}

/// The effort level Claude's settings page offers for "Claude decides", which the new chat's
/// picker leaves out since its own Default entry covers it.
const AGENT_DEFAULT_EFFORT: &str = "default";

/// An effort level's name: its label on the settings page, unless that is just the value.
fn effort_name(level: &SelectChoice) -> String {
    let label = level.label.trim();
    if label.is_empty() || label == level.value {
        tidy_effort_level(&level.value)
    } else {
        label.to_owned()
    }
}

/// "xhigh" and "extra_high" → "Extra high", "low" → "Low".
fn tidy_effort_level(level: &str) -> String {
    match level {
        "xhigh" | "extra_high" => "Extra high".to_owned(),
        other => {
            let words = other.replace(['_', '-'], " ");
            let mut chars = words.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

/// What the next new chat uses when no effort is picked: its agent's, or the provider's.
pub fn chat_default_effort_label() -> String {
    core().with(|core| {
        chats().with(|chats| {
            workflows().with(|workflows| {
                chats
                    .chat_new_agent
                    .as_deref()
                    .and_then(|r| workflows.active_catalog_clone(core).resolve_agent(r).ok())
                    .and_then(|a| a.reasoning_effort)
                    .filter(|e| !e.trim().is_empty())
                    .unwrap_or_else(|| "provider default".to_owned())
            })
        })
    })
}

pub fn chat_new_effort() -> Option<String> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.resolved_chat_new_effort(core, settings))
        })
    })
}

pub fn set_chat_new_effort(effort: Option<String>) {
    chats().update(|s| s.chat_new_effort = effort.filter(|e| !e.trim().is_empty()));
}

pub fn chat_new_agent() -> Option<String> {
    chats().with(|s| s.chat_new_agent.clone())
}

/// Picks the agent for the next new chat, adopting the provider and access it declares.
pub fn set_chat_new_agent(agent: Option<String>) {
    batch(|| {
        core().with_untracked(|core| {
            chats().update(|chats| {
                project_settings().with_untracked(|settings| {
                    workflows().with_untracked(|workflows| {
                        let resolved = agent.as_deref().and_then(|reference| {
                            workflows
                                .active_catalog_clone(core)
                                .resolve_agent(reference)
                                .ok()
                        });
                        if let Some(resolved) = resolved {
                            if let Some(provider) = resolved.provider {
                                chats.choose_chat_new_provider(core, settings, provider);
                            }
                            if let Some(sandbox) = resolved.sandbox {
                                chats.chat_new_sandbox = Some(sandbox);
                            }
                        }
                        chats.chat_new_agent = agent;
                    })
                })
            })
        })
    });
}

pub fn chat_new_sandbox() -> ProjectSandboxMode {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.resolved_chat_new_sandbox(core, settings))
        })
    })
}

pub fn set_chat_new_sandbox(mode: ProjectSandboxMode) {
    chats().update(|s| s.chat_new_sandbox = Some(mode));
}

/// Changes what the open chat's agent may do, from its next message on.
pub fn set_active_chat_sandbox(mode: ProjectSandboxMode) {
    core().with_untracked(|core| {
        chats().update(|chats| {
            let Some(id) = chats.active_chat_id(core).cloned() else {
                return;
            };
            if let Some(chat) = chats.chat_sessions.get_mut(&id)
                && chat.sandbox != mode {
                log::info!(target: "bruk::chat", "chat.sandbox_changed chat_id={id} from={:?} to={mode:?}", chat.sandbox);
                chat.sandbox = mode;
            }
            chats.persist_chat(core, &id);
        })
    });
}

pub fn chat_new_workspace() -> ChatWorkspace {
    core().with(|core| chats().with(|chats| chats.resolved_chat_new_workspace(core)))
}

pub fn set_chat_new_workspace(workspace: ChatWorkspace) {
    chats().update(|s| s.chat_new_workspace = Some(workspace));
}

/// Whether the selected project can give a new chat its own worktree.
pub fn chat_worktree_available() -> bool {
    core().with(|s| s.chat_worktree_available())
}
