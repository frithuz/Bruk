//! Whether a chat's agent and model can be reached (BRUK-104).
//!
//! A chat is **frozen** when its agent isn't added in Settings › Providers, its agent's module is
//! turned off in Settings › Modules or no module Bruk loaded provides it, or its agent's module
//! no longer lists the chat's model. A chat **needs sign-in** when its agent's last check found it
//! signed out or not installed. Either way its transcript stays readable, its composer is locked
//! and it never sends; a frozen chat offers what gives it back and Start Fresh, and one that needs
//! signing in only the agent's page. Both follow what they're read from (the agents added, the
//! modules that are on, each agent's last check and the models it listed), so a chat unlocks by
//! itself once access is back. While Bruk starts its modules nothing is locked for their sake:
//! work waits for them, as it always has.
//!
//! A chat saved with an agent id Bruk can't read is frozen for good (BRUK-136): it lists and opens
//! like any other, its banner says what's wrong with the id, and it offers only Start Fresh.
//!
//! A sign-out a session or turn found that the agent's check can't verify (Claude through Amazon
//! Bedrock or Google Vertex AI says it's signed in without asking AWS or Google) stands until people
//! try again (BRUK-157): the banner says the sign-in was refused and what to do, as the agent's
//! module puts it, and offers Try Again, which lets the agent be tried again and sends the chat's
//! last message again when its last turn failed.

use factory_chat::{ChatSession, ChatSessionSummary, UnreadableProvider};
use factory_config::AgentModuleCheck;
use factory_module_api::agent::{offered_model, pins_model_version};
use factory_types::{AgentProviderId, ProjectId, ProviderLabel};
use nsh_core::prelude::*;

use crate::agent_pages::{AgentModuleReach, agent_module_reach, refresh_account_status};
use crate::chats::{Chats, chats};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::shell::{ActiveView, shell};
use crate::state::{Core, core};

/// Why a chat can't be sent to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatLock {
    /// The chat's agent or model can't be reached.
    Frozen(FrozenChat),
    /// The agent's last check found it signed out or not installed: only signing in (or
    /// installing it) on its page gives the chat back.
    NeedsSignIn {
        provider: AgentProviderId,
        reason: SignInNeeded,
        /// Why it needs signing in, when its module said more than that it isn't signed in (a
        /// Claude sign-in missing a setting, say), as its page says it.
        why: Option<String>,
    },
}

/// Why a chat is frozen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrozenChat {
    /// Its agent isn't added in Settings › Providers.
    NotAdded(AgentProviderId),
    /// The account pinned to this conversation or run is gone or no longer permitted.
    UnavailableAccount {
        provider: AgentProviderId,
        reason: String,
    },
    /// Its agent runs through the module named, which is turned off in Settings › Modules.
    ModuleOff {
        provider: AgentProviderId,
        module: String,
    },
    /// No module Bruk loaded provides its agent.
    NoModule(AgentProviderId),
    /// Its agent's module no longer lists its model.
    ModelGone {
        provider: AgentProviderId,
        model: String,
    },
    /// Its agent has listed no models, so Bruk can't tell whether it offers the model version asked
    /// for (BRUK-909). Only a workflow waits for that: a chat's session finds out as it opens.
    ModelUnverified {
        provider: AgentProviderId,
        model: String,
    },
    /// The agent id it was saved with isn't one Bruk can read, for the reason given (BRUK-136):
    /// nothing gives it back. Only a chat is ever saved so; a workflow step's agent always reads.
    UnreadableAgent { why: String },
}

/// What the agent of a chat that needs signing in lacks, as its last check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInNeeded {
    SignedOut,
    NotInstalled,
    Installing,
    InstallFailed,
    /// A session or turn found it signed out, and its check can't tell whether its login works
    /// (Claude through Amazon Bedrock or Google Vertex AI): only trying again (Retry Step, Try
    /// Again) shows, or signing in again (BRUK-157).
    Refused,
}

impl SignInNeeded {
    /// What a check found, when it keeps chats with the agent from being sent to.
    pub(crate) fn from_check(check: &AgentModuleCheck) -> Option<Self> {
        match check {
            AgentModuleCheck::SignedOut { .. } => Some(Self::SignedOut),
            AgentModuleCheck::NotInstalled => Some(Self::NotInstalled),
            AgentModuleCheck::Installing => Some(Self::Installing),
            AgentModuleCheck::InstallFailed { .. } => Some(Self::InstallFailed),
            // An agent that can't say whether it's signed in may well be (Antigravity), and a
            // check that failed says nothing about the agent: sending says what's wrong.
            AgentModuleCheck::SignInUnknown { .. }
            | AgentModuleCheck::Ready { .. }
            | AgentModuleCheck::CheckFailed { .. } => None,
        }
    }
}

/// What a locked chat's banner offers to give the chat back, besides Start Fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatLockAction {
    /// Adds the agent in Settings › Providers and opens its page there.
    AddAgent(AgentProviderId),
    /// Opens Settings › Modules.
    OpenModules,
    /// Opens the agent's page in Settings › Providers, to sign in or install it there.
    OpenAgentPage(AgentProviderId, SignInNeeded),
    /// Lets the agent be tried again after a sign-out its check couldn't settle (BRUK-157); in a
    /// chat, sends its last message again when its last turn failed.
    TryAgain(AgentProviderId),
}

impl ChatLockAction {
    /// The banner button's label: `"Add Claude"`, `"Open Modules"`, `"Sign In"`.
    pub fn label(&self) -> String {
        match self {
            Self::AddAgent(provider) => format!("Add {}", provider.label()),
            Self::OpenModules => "Open Modules".to_owned(),
            Self::OpenAgentPage(_, SignInNeeded::SignedOut | SignInNeeded::Refused) => {
                "Sign In".to_owned()
            }
            Self::OpenAgentPage(_, SignInNeeded::Installing) => "Show Progress".to_owned(),
            Self::OpenAgentPage(_, SignInNeeded::NotInstalled | SignInNeeded::InstallFailed) => {
                "Install".to_owned()
            }
            Self::TryAgain(_) => "Try Again".to_owned(),
        }
    }
}

impl ChatLock {
    /// The state's name, as the chat's header and the chat list show it.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Frozen(_) => "Frozen",
            Self::NeedsSignIn { .. } => "Needs sign-in",
        }
    }

    pub fn is_frozen(&self) -> bool {
        matches!(self, Self::Frozen(_))
    }

    /// What can't be reached, naming the agent or the model: `"Claude isn't signed in"`.
    pub(crate) fn cause(&self) -> String {
        match self {
            Self::Frozen(FrozenChat::UnavailableAccount { reason, .. }) => reason.clone(),
            Self::Frozen(FrozenChat::NotAdded(provider)) => format!(
                "{} isn't added in Settings \u{203a} Providers",
                provider.label()
            ),
            Self::Frozen(FrozenChat::ModuleOff { provider, module }) => format!(
                "{} runs through the {module} module, which is turned off in Settings \u{203a} Modules",
                provider.label()
            ),
            Self::Frozen(FrozenChat::NoModule(provider)) => {
                format!("No module Bruk loaded provides {}", provider.label())
            }
            Self::Frozen(FrozenChat::ModelGone { provider, model }) => {
                format!("{} no longer offers the model {model}", provider.label())
            }
            Self::Frozen(FrozenChat::ModelUnverified { provider, model }) => format!(
                "{} has listed no models, so Bruk can't verify that it offers {model}",
                provider.label()
            ),
            Self::Frozen(FrozenChat::UnreadableAgent { why }) => {
                format!("Bruk can't read the agent id this chat was saved with ({why})")
            }
            Self::NeedsSignIn {
                provider, reason, ..
            } => {
                let name = provider.label();
                match reason {
                    SignInNeeded::SignedOut => format!("{name} isn't signed in"),
                    SignInNeeded::NotInstalled => format!("{name} isn't installed"),
                    SignInNeeded::Installing => format!("{name} is still installing"),
                    SignInNeeded::InstallFailed => format!("{name} didn't install"),
                    SignInNeeded::Refused => format!("{name}'s sign-in was refused"),
                }
            }
        }
    }

    /// Why the agent needs signing in, when its module said: as its page says it, for the banners.
    fn why(&self) -> Option<&str> {
        match self {
            Self::NeedsSignIn {
                reason: SignInNeeded::SignedOut | SignInNeeded::Refused,
                why: Some(why),
                ..
            } => Some(why.trim()).filter(|why| !why.is_empty()),
            _ => None,
        }
    }

    /// Whether it stands for a sign-out a session or turn found that the agent's check couldn't
    /// settle (BRUK-157), which trying again gets past.
    pub fn is_refused(&self) -> bool {
        matches!(
            self,
            Self::NeedsSignIn {
                reason: SignInNeeded::Refused,
                ..
            }
        )
    }

    /// What can't be reached, and why when the agent's module says, as the banners say it:
    /// `"Claude isn't signed in. Claude signs in with Amazon Bedrock, but its AWS region isn't
    /// set: …"`, with no full stop at the end, for what to do to follow.
    pub fn explained_cause(&self) -> String {
        let cause = self.cause();
        match self.why() {
            Some(why) => format!("{cause}. {}", why.trim_end_matches('.')),
            None => cause,
        }
    }

    /// Why the chat can't be sent to and what gives it back, as its banner
    /// says it: `"Claude isn't signed in. Sign in on its page in Settings › Providers to keep
    /// chatting."`, with why it needs signing in between when its module says.
    pub fn message(&self) -> String {
        let cause = self.explained_cause();
        match self {
            Self::Frozen(FrozenChat::UnavailableAccount { .. }) => {
                format!("{cause}. Restore access to the original account or start a fresh chat.")
            }
            Self::Frozen(FrozenChat::NotAdded(_)) => {
                format!("{cause}, so this chat is frozen. Add it to keep chatting, or start fresh.")
            }
            Self::Frozen(FrozenChat::ModuleOff { .. }) => format!(
                "{cause}, so this chat is frozen. Turn the module on to keep chatting, or start fresh."
            ),
            Self::Frozen(FrozenChat::NoModule(_)) => format!(
                "{cause}, so this chat is frozen. Settings \u{203a} Modules says why a module didn't load. Or start fresh."
            ),
            Self::Frozen(FrozenChat::ModelGone { .. }) => format!(
                "{cause} this chat uses, so it is frozen. Start fresh to go on with a model it offers."
            ),
            Self::Frozen(FrozenChat::ModelUnverified { .. }) => format!(
                "{cause}. Check it on its page in Settings \u{203a} Providers to keep chatting, or start fresh."
            ),
            Self::Frozen(FrozenChat::UnreadableAgent { .. }) => format!(
                "{cause}, so this chat is read-only. Start fresh to go on with another agent."
            ),
            Self::NeedsSignIn { reason, .. } => match reason {
                SignInNeeded::SignedOut => format!(
                    "{cause}. Sign in on its page in Settings \u{203a} Providers to keep chatting."
                ),
                SignInNeeded::NotInstalled | SignInNeeded::InstallFailed => format!(
                    "{cause}. Install it on its page in Settings \u{203a} Providers to keep chatting."
                ),
                SignInNeeded::Installing => {
                    format!("{cause}. This chat goes on once it's installed.")
                }
                SignInNeeded::Refused => format!("{cause}. Try Again once that's fixed."),
            },
        }
    }

    /// Why a new chat with this agent and model can't start, as its composer says it beside what
    /// [`ChatLock::action`] offers.
    pub(crate) fn new_chat_message(&self) -> String {
        let cause = self.explained_cause();
        match self {
            // The model may have been picked for another agent before this one took over.
            Self::Frozen(FrozenChat::ModelGone { provider, model }) => format!(
                "{} doesn't offer the model {model}. Pick another model.",
                provider.label()
            ),
            Self::Frozen(FrozenChat::NoModule(_)) => {
                format!("{cause}. Open Settings › Modules to see why.")
            }
            Self::Frozen(_) => format!("{cause}. Pick another agent."),
            Self::NeedsSignIn { reason, .. } => match reason {
                SignInNeeded::SignedOut => format!(
                    "{cause}. Sign in on its page in Settings \u{203a} Providers to chat with it."
                ),
                SignInNeeded::NotInstalled | SignInNeeded::InstallFailed => format!(
                    "{cause}. Install it on its page in Settings \u{203a} Providers to chat with it."
                ),
                SignInNeeded::Installing => format!("{cause}. Chat with it once it's installed."),
                SignInNeeded::Refused => format!(
                    "{cause}. Try Again once that's fixed, or sign in again on its page in Settings \u{203a} Providers."
                ),
            },
        }
    }

    /// What the banner offers to give the chat back, besides Start Fresh: nothing gives back a
    /// model its agent no longer lists, or an agent id Bruk can't read.
    pub fn action(&self) -> Option<ChatLockAction> {
        match self {
            Self::Frozen(FrozenChat::NotAdded(provider)) => {
                Some(ChatLockAction::AddAgent(provider.clone()))
            }
            Self::Frozen(FrozenChat::ModuleOff { .. } | FrozenChat::NoModule(_)) => {
                Some(ChatLockAction::OpenModules)
            }
            Self::Frozen(
                FrozenChat::ModelGone { .. }
                | FrozenChat::ModelUnverified { .. }
                | FrozenChat::UnavailableAccount { .. }
                | FrozenChat::UnreadableAgent { .. },
            ) => None,
            Self::NeedsSignIn {
                provider,
                reason: SignInNeeded::Refused,
                ..
            } => Some(ChatLockAction::TryAgain(provider.clone())),
            Self::NeedsSignIn {
                provider, reason, ..
            } => Some(ChatLockAction::OpenAgentPage(provider.clone(), *reason)),
        }
    }

    /// Whether the banner offers Start Fresh: a frozen chat does, one that needs signing in
    /// doesn't.
    pub fn offers_start_fresh(&self) -> bool {
        self.is_frozen()
    }

    /// The agent to check again as the chat opens, when what locks the chat comes from its last
    /// check, which may be out of date.
    pub(crate) fn agent_to_check_again(&self) -> Option<&AgentProviderId> {
        match self {
            Self::NeedsSignIn { provider, .. }
            | Self::Frozen(
                FrozenChat::ModelGone { provider, .. }
                | FrozenChat::ModelUnverified { provider, .. },
            ) => Some(provider),
            Self::Frozen(_) => None,
        }
    }
}

/// Why a chat saved with an agent id Bruk can't read can't be sent to, if it was saved so.
fn unreadable_lock(unreadable: Option<&UnreadableProvider>) -> Option<ChatLock> {
    unreadable.map(|unreadable| {
        ChatLock::Frozen(FrozenChat::UnreadableAgent {
            why: unreadable.error.clone(),
        })
    })
}

impl Core {
    pub(super) fn locked_chat_account(
        &self,
        provider: &AgentProviderId,
        id: &str,
        model: Option<&str>,
        settings: Option<&factory_config::ProjectSettings>,
    ) -> Option<ChatLock> {
        if let Some(reason) =
            crate::accounts::policy_problem(&self.preferences, settings, provider, id, false)
        {
            // A missing original login cannot be repaired by adding a new account.
            let reason = if self.preferences.agent_account(id).is_none() {
                format!("The original {} account is unavailable", provider.label())
            } else {
                reason
            };
            return Some(ChatLock::Frozen(FrozenChat::UnavailableAccount {
                provider: provider.clone(),
                reason,
            }));
        }
        self.account_lock(provider, id, model, true)
            .filter(|lock| !matches!(lock, ChatLock::Frozen(FrozenChat::ModelUnverified { .. })))
    }

    pub(crate) fn chat_session_lock_in(
        &self,
        chat: &ChatSession,
        settings: &ProjectSettingsState,
    ) -> Option<ChatLock> {
        unreadable_lock(chat.unreadable_provider()).or_else(|| {
            let project = self
                .factory
                .project(chat.project_id)
                .map_or(chat.project_name.as_str(), |p| p.name.as_str());
            self.locked_chat_account(
                &chat.provider,
                chat.pinned_account(),
                chat.model.as_deref(),
                settings.project_settings.get(project),
            )
        })
    }

    pub(crate) fn chat_session_lock(&self, chat: &ChatSession) -> Option<ChatLock> {
        if let Some(lock) = unreadable_lock(chat.unreadable_provider()) {
            return Some(lock);
        }
        project_settings().with(|settings| self.chat_session_lock_in(chat, settings))
    }

    /// Why a chat with `provider` and `model` (`None`: the default) can't be sent to, if it
    /// can't. Reads the agents added, what the module host says of their modules, each agent's
    /// last check and the models it listed, so it follows each of them changing. An agent a
    /// session or turn has just found signed out counts as signed out at once.
    #[cfg(test)]
    pub(crate) fn chat_lock(
        &self,
        provider: &AgentProviderId,
        model: Option<&str>,
    ) -> Option<ChatLock> {
        self.agent_lock(provider, model, true)
    }

    /// Why a run already going can't run a step with `provider` and `model` now, if it can't:
    /// as a chat reads it, except that an agent a session or turn has just
    /// found signed out counts as signed out only once its check confirms it (BRUK-125). Until
    /// then a step that reaches the agent finds out for itself, so a finding the check overturns
    /// holds no run but the one whose step found it.
    pub(crate) fn step_lock(
        &self,
        provider: &AgentProviderId,
        model: Option<&str>,
    ) -> Option<ChatLock> {
        self.agent_lock(provider, model, false)
    }

    /// What needs signing in (or installing) before `provider` can run, as its last check found,
    /// if anything. A sign-out a session or turn found that no check has settled counts only
    /// `with_findings`: none has answered since, or the one that did couldn't tell whether the
    /// login works, which stands as refused (BRUK-157).
    pub(crate) fn sign_in_needed(
        &self,
        id: impl AsRef<str>,
        with_findings: bool,
    ) -> Option<SignInNeeded> {
        let id = id.as_ref();
        if !with_findings && self.sign_out_found(id) {
            return None;
        }
        let check = self.preferences.agent_modules.last_check(id)?;
        if self.account_sign_out_kept(id) && matches!(check, AgentModuleCheck::SignedOut { .. }) {
            return Some(SignInNeeded::Refused);
        }
        SignInNeeded::from_check(check)
    }

    /// Why `provider` needs signing in, as its last check found, when its module said.
    pub(crate) fn sign_in_reason(&self, id: impl AsRef<str>) -> Option<String> {
        match self.preferences.agent_modules.last_check(id.as_ref()) {
            Some(AgentModuleCheck::SignedOut { reason, .. }) => reason.clone(),
            _ => None,
        }
    }

    /// [`Core::chat_lock`], or [`Core::step_lock`] without `with_findings`.
    fn agent_lock(
        &self,
        provider: &AgentProviderId,
        model: Option<&str>,
        with_findings: bool,
    ) -> Option<ChatLock> {
        let Some(id) = self.preferences.default_agent_account_id(provider) else {
            return Some(ChatLock::Frozen(FrozenChat::NotAdded(provider.clone())));
        };
        self.account_lock(provider, id, model, with_findings)
    }

    pub(crate) fn account_lock(
        &self,
        provider: &AgentProviderId,
        id: &str,
        model: Option<&str>,
        with_findings: bool,
    ) -> Option<ChatLock> {
        let Some(account) = self
            .preferences
            .agent_account(id)
            .filter(|a| a.provider == *provider)
        else {
            return Some(ChatLock::Frozen(FrozenChat::UnavailableAccount {
                provider: provider.clone(),
                reason: format!("The selected {} account is unavailable", provider.label()),
            }));
        };
        match agent_module_reach(provider) {
            // While Bruk starts its modules, work waits for them rather than freezing.
            AgentModuleReach::Unknown => return None,
            AgentModuleReach::TurnedOff(module) => {
                return Some(ChatLock::Frozen(FrozenChat::ModuleOff {
                    provider: provider.clone(),
                    module,
                }));
            }
            AgentModuleReach::Missing => {
                return Some(ChatLock::Frozen(FrozenChat::NoModule(provider.clone())));
            }
            AgentModuleReach::Provided => {}
        }
        // A signed-out agent may list fewer models than it offers once signed in, so signing in
        // comes before its models are trusted.
        if let Some(reason) = self.sign_in_needed(id, with_findings) {
            return Some(ChatLock::NeedsSignIn {
                provider: provider.clone(),
                reason,
                why: self.sign_in_reason(id),
            });
        }
        let model = model.map(str::trim).filter(|model| !model.is_empty())?;
        let listed = &account.available_models;
        // Until the agent's module has listed its models, the model is unknown, not gone. Only one
        // pinned to a version has to be known to be there.
        if listed.is_empty() {
            return pins_model_version(model).then(|| {
                ChatLock::Frozen(FrozenChat::ModelUnverified {
                    provider: provider.clone(),
                    model: model.to_owned(),
                })
            });
        }
        let choices = listed
            .iter()
            .map(|offered| (offered.value.as_str(), offered.display_name.as_str()));
        offered_model(model, choices).is_none().then(|| {
            ChatLock::Frozen(FrozenChat::ModelGone {
                provider: provider.clone(),
                model: model.to_owned(),
            })
        })
    }
}

/// Why the open chat can't be sent to, if it can't. An archived chat has a banner of its own.
pub fn active_chat_lock() -> Option<ChatLock> {
    core().with(|core| {
        chats().with(|chats| {
            let chat = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))
                .filter(|chat| !chat.is_archived())?;
            core.chat_session_lock(chat)
        })
    })
}

/// Why the chat a chat list row shows can't be sent to, if it can't (an archived one is just
/// archived).
pub fn chat_summary_lock(chat: &ChatSessionSummary) -> Option<ChatLock> {
    if chat.archived_at.is_some() {
        return None;
    }
    unreadable_lock(chat.unreadable_provider.as_ref()).or_else(|| {
        core().with(|core| {
            project_settings().with(|settings| {
                core.locked_chat_account(
                    &chat.provider,
                    chat.account_id
                        .as_deref()
                        .unwrap_or_else(|| chat.provider.as_str()),
                    chat.model.as_deref(),
                    settings.project_settings.get(&chat.project_name),
                )
            })
        })
    })
}

/// Checks the agent of the chat `chat_id` again when what locks the chat comes from the agent's
/// last check (signed out, not installed, a model it no longer listed), which may be out of date.
/// Called as the chat opens.
pub(crate) fn recheck_locked_chat_agent(chat_id: &str) {
    let provider = core().with_untracked(|core| {
        chats().with_untracked(|chats| {
            let chat = chats.chat_sessions.get(chat_id)?;
            if chat.is_archived() {
                return None;
            }
            core.chat_session_lock(chat)?.agent_to_check_again()?;
            Some(chat.pinned_account().to_owned())
        })
    });
    if let Some(provider) = provider {
        refresh_account_status(&provider);
    }
}

impl Chats {
    /// Sets the composer up for a new chat in the project of the frozen chat `id`, with the
    /// chat's access and workspace and an agent that can run: the chat's own (with its default
    /// model) when it can, else the project's default or the first agent added that can. Leaves
    /// the frozen chat as it is, and says which project the new chat is in.
    pub(crate) fn prepare_fresh_chat(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        id: &str,
    ) -> Option<ProjectId> {
        let chat = self.chat_sessions.get(id)?;
        let pid = chat.project_id;
        let provider = chat.provider.clone();
        let (sandbox, workspace) = (chat.sandbox, chat.workspace);
        let project_settings = core
            .factory
            .project(pid)
            .and_then(|project| settings.project_settings.get(&project.name));
        let runnable = core.runnable_chat_provider(project_settings, Some(&provider));
        log::info!(
            target: "bruk::chat",
            "chat.start_fresh chat_id={id} provider={} new_provider={}",
            provider.label(),
            runnable.as_ref().map_or_else(|| "none".to_owned(), ProviderLabel::label)
        );
        self.chat_selected.remove(&pid);
        self.reset_chat_composer();
        self.chat_new_sandbox = Some(sandbox);
        self.chat_new_workspace = Some(workspace);
        self.chat_new_provider = runnable;
        Some(pid)
    }
}

/// Opens a new chat in the project of the frozen chat `id` ([`Chats::prepare_fresh_chat`]). The
/// frozen chat stays as it is.
pub fn start_fresh_from_chat(id: &str) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    project_settings().with_untracked(|settings| {
                        let Some(pid) = chats.prepare_fresh_chat(core, settings, id) else {
                            return;
                        };
                        core.selected_project = Some(pid);
                        shell.expanded_projects.insert(pid);
                        shell.active_view = ActiveView::Chat;
                        shell.status_message = None;
                    })
                })
            })
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> AgentProviderId {
        AgentProviderId::from_static("claude")
    }

    #[test]
    fn a_chat_needs_sign_in_while_its_agent_is_signed_out_or_not_installed() {
        let version = || "1.2.0".to_owned();
        let found = |check: AgentModuleCheck| SignInNeeded::from_check(&check);
        assert_eq!(
            found(AgentModuleCheck::SignedOut {
                version: version(),
                reason: None,
            }),
            Some(SignInNeeded::SignedOut)
        );
        assert_eq!(
            found(AgentModuleCheck::NotInstalled),
            Some(SignInNeeded::NotInstalled)
        );
        assert_eq!(
            found(AgentModuleCheck::Installing),
            Some(SignInNeeded::Installing)
        );
        assert_eq!(
            found(AgentModuleCheck::InstallFailed {
                message: "boom".to_owned()
            }),
            Some(SignInNeeded::InstallFailed)
        );
        // An agent that can't say (Antigravity) may well be signed in, and a check that failed
        // says nothing of the agent: sending says what's wrong.
        assert_eq!(
            found(AgentModuleCheck::SignInUnknown { version: version() }),
            None
        );
        assert_eq!(
            found(AgentModuleCheck::CheckFailed {
                message: "boom".to_owned()
            }),
            None
        );
        assert_eq!(
            found(AgentModuleCheck::Ready {
                version: version(),
                account: None,
                plan: None,
            }),
            None
        );
    }

    #[test]
    fn a_locked_chat_says_why_and_offers_only_what_gives_it_back() {
        let signed_out = ChatLock::NeedsSignIn {
            provider: claude(),
            reason: SignInNeeded::SignedOut,
            why: None,
        };
        assert_eq!(signed_out.label(), "Needs sign-in");
        assert_eq!(
            signed_out.message(),
            "Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to keep chatting."
        );
        assert_eq!(signed_out.action().unwrap().label(), "Sign In");
        assert!(!signed_out.offers_start_fresh());
        assert_eq!(signed_out.agent_to_check_again(), Some(&claude()));

        let not_installed = ChatLock::NeedsSignIn {
            provider: claude(),
            reason: SignInNeeded::NotInstalled,
            why: None,
        };
        assert_eq!(
            not_installed.message(),
            "Claude isn't installed. Install it on its page in Settings \u{203a} Providers to keep chatting."
        );
        assert_eq!(not_installed.action().unwrap().label(), "Install");
        assert_eq!(
            not_installed.new_chat_message(),
            "Claude isn't installed. Install it on its page in Settings \u{203a} Providers to chat with it."
        );

        // A sign-in that can't work says why, as the agent's page does.
        let broken = ChatLock::NeedsSignIn {
            provider: claude(),
            reason: SignInNeeded::SignedOut,
            why: Some("Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page.".to_owned()),
        };
        assert_eq!(
            broken.message(),
            "Claude isn't signed in. Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page. Sign in on its page in Settings \u{203a} Providers to keep chatting."
        );
        assert_eq!(
            broken.new_chat_message(),
            "Claude isn't signed in. Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page. Sign in on its page in Settings \u{203a} Providers to chat with it."
        );
        // The short cause, for the status line and a run's summary, leaves it out.
        assert_eq!(broken.cause(), "Claude isn't signed in");

        let module_off = ChatLock::Frozen(FrozenChat::ModuleOff {
            provider: claude(),
            module: "Claude".to_owned(),
        });
        assert_eq!(
            module_off.message(),
            "Claude runs through the Claude module, which is turned off in Settings \u{203a} Modules, so this chat is frozen. Turn the module on to keep chatting, or start fresh."
        );
        assert_eq!(module_off.action(), Some(ChatLockAction::OpenModules));
        assert!(module_off.offers_start_fresh());
        assert_eq!(module_off.agent_to_check_again(), None);

        let missing = ChatLock::Frozen(FrozenChat::NoModule(claude()));
        assert_eq!(missing.action(), Some(ChatLockAction::OpenModules));
        assert_eq!(
            missing.new_chat_message(),
            "No module Bruk loaded provides Claude. Open Settings › Modules to see why."
        );

        // Nothing gives back a model the agent no longer lists: only Start Fresh.
        let model_gone = ChatLock::Frozen(FrozenChat::ModelGone {
            provider: claude(),
            model: "claude-old".to_owned(),
        });
        assert_eq!(
            model_gone.message(),
            "Claude no longer offers the model claude-old this chat uses, so it is frozen. Start fresh to go on with a model it offers."
        );
        assert_eq!(model_gone.action(), None);
        assert!(model_gone.offers_start_fresh());
        assert_eq!(model_gone.agent_to_check_again(), Some(&claude()));
        assert_eq!(
            model_gone.new_chat_message(),
            "Claude doesn't offer the model claude-old. Pick another model."
        );
    }
}
