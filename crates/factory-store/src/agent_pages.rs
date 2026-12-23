//! Agent settings pages drawn from what each agent module reports (BRUK-67).
//!
//! Settings › Providers shows each agent's page built from its module, through the module
//! host: who the agent is and its caveats
//! ([`AgentDescriptor`]), whether it is installed and signed in ([`AgentStatus`]), and its
//! settings ([`SettingsSchema`]). Bruk draws all of it itself; nothing here knows which agent it
//! is showing.
//!
//! Every call into the host blocks, so each runs on a worker thread and its answer is applied on
//! the UI thread. Status checks (BRUK-37) go through the host's `refresh_status`, whose sequence
//! numbers drop an answer that a newer check overtook. An agent is checked at launch, when its
//! page opens, on Check Again, and after installs, sign-ins and settings changes, and at once when
//! a session or turn finds it signed out, which counts as signed out for chats and new runs until
//! that check answers (BRUK-117), and for runs already going only once it confirms it (BRUK-125).
//! A check whose module can't ask the agent's provider whether the login works (Claude through
//! Amazon Bedrock or Google Vertex AI, [`AgentStatus::sign_in_unverified`]) doesn't settle such a
//! sign-out: it stands, saying what to do, until people try the step or chat again (Retry Step, Try
//! Again), sign in again, or a check finds the login changed (BRUK-157).
//! What each check finds is kept in Preferences for the agent's row, and the models and effort
//! levels it lists, as the agent's sessions offer them (BRUK-138), fill the agent's pickers and are
//! kept with it. A value saved on the page that its field no longer offers stays saved, and the
//! page says what sessions use instead (BRUK-158).
//! Installs and sign-ins are followed while they run:
//! their progress, the page to sign in at and the device code show as the module reports them,
//! and a sign-in's time left every second.
//! Pages are kept in a signal of their own, so following an install doesn't draw the rest of the
//! app again.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::pin,
    sync::{Arc, Mutex, OnceLock, PoisonError, mpsc},
    task::Poll,
    time::Duration,
};

use factory_config::AgentModuleCheck;
use factory_module_api::{
    CancelToken, Module, ModuleError, ProgressReport, ProgressSink,
    agent::{
        AccountRef, AgentDescriptor, AgentError, AgentStatus, AuthEvent, AuthMethodKind,
        AuthStatus, InstallRequest, InstallStatus, LoginOwnership, SignInRequest,
    },
    secret::SecretString,
    services::SettingsScope,
    settings::{FieldProblem, SelectChoice, SettingActionOutcome, SettingsMap, SettingsSchema},
};
use factory_modules::{
    BrowserOpener, HostError, HostState, HostWaitError, ModuleHost, STARTING_AGENTS,
    SignInProgress, effort_choices, unoffered_value_hints,
};
use factory_types::{AgentProviderId, ClaudeModelOption, ProviderLabel};
use nsh_core::prelude::*;

use crate::{
    events::{AppEvent, publish},
    host::{SettingsSaves, module_host_slot, when_module_host_ready},
    in_flight::{Activity, work_in_flight},
    jobs::{
        Landing, ThreadChannelRx, ThreadChannelTx, WorkerPanicked, catch_worker_panic,
        run_in_background, thread_channel,
    },
    preferences::preferences_window,
    secrets::secrets,
    state::{Core, core},
};

/// How often a running sign-in's page is drawn again while it reports nothing, for its time left.
const COUNTDOWN_EVERY: Duration = Duration::from_secs(1);

/// A module-backed agent's settings page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentModulePage {
    /// Why there is no page: the module host hasn't started, or no module provides the agent.
    pub unavailable: Option<String>,
    pub descriptor: Option<AgentDescriptor>,
    pub schema: Option<SettingsSchema>,
    /// What is saved on the page (defaults not filled in).
    pub values: SettingsMap,
    /// Values that weren't saved because they don't fit their fields.
    pub problems: Vec<FieldProblem>,
    pub status: Option<AgentStatus>,
    /// The page is being read from the module.
    pub loading: bool,
    pub checking_status: bool,
    /// The settings action whose button was pressed and hasn't finished.
    pub action_running: Option<String>,
    pub install: Option<InstallActivity>,
    pub sign_in: Option<SignInActivity>,
    pub signing_out: bool,
    pub error: Option<String>,
    pub feedback: Option<String>,
    /// A check the user asked for hasn't answered yet, so the answer that lands says what it found.
    explicit_check: bool,
    // UI request order is independent of the host's checks for session opens.
    requested_check: u64,
    /// The page waits for the module host to start, to read itself once it has.
    waiting_for_host: bool,
}

impl AgentModulePage {
    /// The agent's name, or the provider's when the module hasn't said yet ([`agent_label`]).
    pub fn name(&self, provider: &AgentProviderId) -> String {
        self.descriptor
            .as_ref()
            .map_or_else(|| agent_label(provider), |d| d.name.clone())
    }

    /// What sessions use in place of each value saved on the page that its field no longer
    /// offers, by field (BRUK-158): an effort level the agent's sessions stopped listing, say.
    /// Saving the page keeps such a value until people pick another.
    pub fn hints(&self, provider: &AgentProviderId) -> BTreeMap<String, String> {
        self.schema
            .as_ref()
            .map(|schema| unoffered_value_hints(schema, &self.values, &self.name(provider)))
            .unwrap_or_default()
    }
}

/// An install, update or update check that is running.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallActivity {
    /// Only checking whether an update is available.
    pub checking: bool,
    pub progress: Option<ProgressReport>,
    /// Cancel was pressed.
    pub stopping: bool,
}

/// A sign-in that is running, as the page shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SignInActivity {
    pub method_id: String,
    pub method_label: String,
    pub kind: Option<AuthMethodKind>,
    /// The page to sign in at, and whether it's open already (the agent or Bruk opened it).
    pub url: Option<(String, bool)>,
    /// The code to enter, and where.
    pub device_code: Option<(String, String)>,
    pub message: Option<String>,
    /// Whole seconds until the sign-in gives up.
    pub seconds_left: u64,
    /// Cancel was pressed or the timeout passed, and the sign-in is stopping.
    pub stopping: bool,
}

impl SignInActivity {
    fn update_from(&mut self, progress: &SignInProgress) {
        self.url = progress.url().map(|(url, opened)| (url.to_owned(), opened));
        self.device_code = progress
            .device_code()
            .map(|(code, url)| (code.to_owned(), url.to_owned()));
        self.message = progress.message().map(str::to_owned);
        self.seconds_left = progress.time_left().as_secs();
        self.stopping |= progress.stopping;
    }
}

#[derive(Clone, Default)]
struct AgentPages(BTreeMap<String, AgentModulePage>);

fn account_ref(id: &str) -> Option<AccountRef> {
    let provider = AgentProviderId::new(id.split(':').next()?).ok()?;
    AccountRef::new(&provider, id).ok()
}

fn accounts_for(provider: &AgentProviderId) -> Vec<AccountRef> {
    core().with_untracked(|s| {
        s.preferences
            .agent_accounts()
            .into_iter()
            .filter(|a| a.provider == *provider)
            .filter_map(|a| AccountRef::new(provider, &a.id).ok())
            .collect()
    })
}

fn exists(account: &AccountRef) -> bool {
    core().with_untracked(|s| {
        s.preferences
            .agent_account(account.id())
            .is_some_and(|a| &a.provider == account.provider())
    })
}

/// An installation belongs to the provider. Its progress follows every account page.
pub(crate) fn installing(provider: &AgentProviderId) -> bool {
    installs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(provider.as_str())
}

fn shared_install(pages: &AgentPages, provider: &AgentProviderId) -> Option<InstallActivity> {
    pages.0.iter().find_map(|(id, page)| {
        page.install
            .as_ref()
            .filter(|_| id.split(':').next() == Some(provider.as_str()))
            .cloned()
    })
}

fn pages() -> Signal<AgentPages> {
    global::<AgentPages>()
}

/// `provider`'s page as it stands (empty until [`ensure_agent_module_page`] has read it).
pub fn agent_module_page(provider: &AccountRef) -> AgentModulePage {
    pages().with(|pages| {
        let mut page = pages.0.get(provider.id()).cloned().unwrap_or_default();
        page.install = shared_install(pages, provider.provider());
        page
    })
}

fn page_untracked(provider: &AccountRef) -> AgentModulePage {
    pages().with_untracked(|pages| pages.0.get(provider.id()).cloned().unwrap_or_default())
}

/// Changes `provider`'s page, and draws it again only when something changed.
fn update_page(provider: &AccountRef, f: impl FnOnce(&mut AgentModulePage)) {
    let mut page = page_untracked(provider);
    let before = page.clone();
    f(&mut page);
    if page != before {
        pages().update(|pages| {
            pages.0.insert(provider.id().to_owned(), page);
        });
    }
}

/// What a call into the host whose worker panicked fails with, as a turn whose worker panicked
/// does.
fn panicked_call(panicked: WorkerPanicked) -> HostError {
    HostError::Agent(AgentError::other(panicked.to_string()))
}

/// A host call's answer from a worker, with a panic in the worker as the error.
fn host_answer<T>(answer: Result<Result<T, HostError>, WorkerPanicked>) -> Result<T, HostError> {
    answer.unwrap_or_else(|panicked| Err(panicked_call(panicked)))
}

/// A provider ID can be reused by an updated package and by a different
/// profile. A completion belongs to the registration the user acted on.
#[derive(Clone)]
struct ProviderRevision {
    host: std::sync::Weak<ModuleHost>,
    provider: AgentProviderId,
    owner: Option<(factory_module_api::ModuleId, Option<u64>)>,
}

impl ProviderRevision {
    fn capture(host: &Arc<ModuleHost>, provider: &AgentProviderId) -> Self {
        let owner = host.agent(provider.as_str()).map(|agent| {
            let revision = host.native_revision(agent.module_id.as_str());
            (agent.module_id, revision)
        });
        Self {
            host: Arc::downgrade(host),
            provider: provider.clone(),
            owner,
        }
    }

    fn current(&self) -> bool {
        self.host.upgrade().is_some_and(|host| {
            crate::host::is_current_host(&host)
                && Self::capture(&host, &self.provider).owner == self.owner
        })
    }
}

/// The host and the agent's id, or why the page can't be shown. While another Bruk folder's
/// host replaces the one that is up, the page waits for the new one.
fn host_for(provider: &AgentProviderId) -> Result<Arc<ModuleHost>, Unavailable> {
    let label = provider.label();
    let host = match module_host_slot().state() {
        HostState::Ready(host) => host,
        HostState::Starting => {
            return Err(Unavailable::Starting(format!(
                "{STARTING_AGENTS} {label}\u{2019}s page shows once they\u{2019}re ready."
            )));
        }
        HostState::NotRunning => {
            return Err(Unavailable::Missing(HostWaitError::NotRunning.to_string()));
        }
        HostState::Failed(reason) => {
            return Err(Unavailable::Missing(
                HostWaitError::Failed(reason).to_string(),
            ));
        }
    };
    if !host.provides(provider.as_str()) {
        if let Some(module) = host
            .module_for_agent(provider.as_str())
            .filter(|module| !module.enabled)
        {
            return Err(Unavailable::Missing(format!(
                "{label} runs through the {} module, which is turned off. Turn it on in Settings \u{203a} Modules.",
                module.manifest.name
            )));
        }
        let why = host
            .failures()
            .first()
            .map(|failure| format!(" A module didn't load: {}.", failure.error))
            .unwrap_or_default();
        return Err(Unavailable::Missing(format!(
            "No agent module for {label} is loaded.{why}"
        )));
    }
    Ok(host)
}

enum Unavailable {
    Starting(String),
    Missing(String),
}

/// Reads `provider`'s page from its module unless it has been read (or is being read) already.
/// Called when the page is shown. A check already running (the one at launch) gives the page its
/// status, so the page asks for none of its own.
pub fn ensure_agent_module_page(provider: &AccountRef) {
    let page = page_untracked(provider);
    if page.loading || page.descriptor.is_some() {
        return;
    }
    load_page(provider, Reading::Shown);
}

/// Reads `provider`'s page from its module again: who it is, its settings and its status.
pub fn load_agent_module_page(provider: &AccountRef) {
    load_page(provider, Reading::Again);
}

/// Why a page is read from its module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// It is shown for the first time: a check already running brings its status.
    Shown,
    /// Something changed, or people asked (Try Again, Check Again, its module turned on or off):
    /// it is checked again whatever is running, since a check that started before the change may
    /// not have seen it.
    Again,
}

fn load_page(provider: &AccountRef, reading: Reading) {
    let host = match host_for(provider.provider()) {
        Ok(host) => host,
        Err(Unavailable::Starting(reason)) => {
            let waiting = page_untracked(provider).waiting_for_host;
            update_page(provider, |page| {
                page.loading = true;
                page.unavailable = Some(reason);
                page.waiting_for_host = true;
            });
            // One wait at a time: asked to read itself again meanwhile (Check Again), the page
            // still reads itself once the host is up, and waits the whole [`factory_modules::HOST_START_LIMIT`].
            if !waiting {
                let provider = provider.clone();
                when_module_host_ready(move |started| match started {
                    // Try Again waits the whole time again.
                    Err(err @ HostWaitError::TimedOut(_)) => update_page(&provider, |page| {
                        page.waiting_for_host = false;
                        page.loading = false;
                        page.unavailable = Some(err.to_string());
                    }),
                    _ => {
                        update_page(&provider, |page| page.waiting_for_host = false);
                        load_page(&provider, reading);
                    }
                });
            }
            return;
        }
        Err(Unavailable::Missing(reason)) => {
            update_page(provider, |page| {
                page.loading = false;
                page.unavailable = Some(reason);
            });
            return;
        }
    };
    update_page(provider, |page| {
        page.loading = true;
        page.unavailable = None;
    });
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: reading it", id.id()),
        move || {
            let slug = id.id();
            let descriptor = host
                .agent(id.provider().as_str())
                .map(|info| info.descriptor);
            let schema = host.settings_schema(slug);
            let values = host.settings(slug, SettingsScope::Global);
            (descriptor, schema, values)
        },
        move |answer| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let (descriptor, schema, values) = match answer {
                Ok(answer) => answer,
                Err(panicked) => {
                    update_page(provider, |page| {
                        page.loading = false;
                        page.error =
                            Some(format!("Bruk couldn't read the settings page: {panicked}"));
                    });
                    return;
                }
            };
            update_page(provider, |page| {
                page.loading = false;
                page.descriptor = descriptor;
                match schema {
                    Ok(schema) => page.schema = Some(schema),
                    Err(err) => {
                        page.schema = None;
                        page.error = Some(format!("Bruk couldn't read the settings page: {err}"));
                    }
                }
                match values {
                    Ok(values) => page.values = values,
                    Err(err) => {
                        page.error = Some(format!("Bruk couldn't read the saved settings: {err}"))
                    }
                }
            });
            // A page first shown while a check runs (the launch's) gets its status from that one.
            if reading == Reading::Again || !page_untracked(provider).checking_status {
                check_status(provider, false);
            }
        },
    );
}

/// Says on `provider`'s page and row whether it can run, after its module was turned on or off
/// in Settings › Modules: its page is read again if it was shown, and an added agent is checked
/// again.
pub(crate) fn agent_module_switched(provider: &AgentProviderId) {
    if let Some(cancel) = installs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(provider.as_str())
    {
        cancel.cancel();
    }
    for account in accounts_for(provider) {
        if pages().with_untracked(|p| p.0.contains_key(account.id())) {
            update_page(&account, |page| *page = AgentModulePage::default());
            load_agent_module_page(&account);
        } else {
            check_status(&account, false);
        }
    }
}

pub fn refresh_agent_module_status(provider: &AgentProviderId) {
    for account in accounts_for(provider) {
        check_status(&account, false);
    }
}

pub(crate) fn refresh_account_status(id: &str) {
    if let Some(account) = account_ref(id).filter(exists) {
        check_status(&account, false);
    }
}

pub(crate) fn account_found_signed_out(id: &str) {
    let Some(account) = account_ref(id).filter(exists) else {
        return;
    };
    let version = core().with_untracked(|s| {
        s.preferences
            .agent_modules
            .last_check(id)
            .and_then(AgentModuleCheck::version)
            .map(str::to_owned)
    });
    log::info!(
        target: "bruk::modules",
        "agent.found_signed_out agent={} version={version:?}",
        account.provider().as_str()
    );
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    if core.note_found_signed_out(id) {
                        core.persist_preferences(prefs_window, secrets);
                    }
                })
            })
        })
    });
    check_status(&account, false);
}

impl Core {
    /// Keeps that a session or turn found `provider` signed out (BRUK-117), before any check says
    /// so: its last check says signed out, with the version the one before found (and why it needs
    /// signing in, when that one said so). Unless that one said signed out already, runs already
    /// going don't count it until a check confirms it (BRUK-125). Says whether its last check
    /// changed, so it is saved.
    pub(crate) fn note_found_signed_out(&mut self, provider: impl AsRef<str>) -> bool {
        let slug = provider.as_ref();
        let last = self.preferences.agent_modules.last_check(slug);
        let confirmed =
            matches!(last, Some(AgentModuleCheck::SignedOut { .. })) && !self.sign_out_found(slug);
        let version = last
            .and_then(AgentModuleCheck::version)
            .map(str::to_owned)
            .unwrap_or_default();
        let reason = match last {
            Some(AgentModuleCheck::SignedOut { reason, .. }) => reason.clone(),
            _ => None,
        };
        if !confirmed {
            self.unchecked_sign_outs.insert(slug.to_owned());
        }
        self.preferences
            .agent_modules
            .record_check(slug, AgentModuleCheck::SignedOut { version, reason })
    }

    /// Keeps what a check of `provider`'s found as its last check, which settles a sign-out a
    /// session or turn found before it answered (BRUK-125). Says whether its last check changed,
    /// so it is saved.
    ///
    /// Unless its module said it couldn't ask the agent's provider whether the login works
    /// (`sign_in_unverified`, what to do when the provider refuses it): then a sign-in it finds
    /// doesn't settle a sign-out a session or turn found, which stands, with that as why, and what
    /// the check found comes back once people try again ([`Core::settle_kept_sign_out`],
    /// BRUK-157). Any other check settles it.
    pub(crate) fn note_agent_check(
        &mut self,
        provider: impl AsRef<str>,
        check: AgentModuleCheck,
        sign_in_unverified: Option<&str>,
    ) -> bool {
        let slug = provider.as_ref();
        let found = self.sign_out_found(slug);
        self.unchecked_sign_outs.remove(slug);
        let modules = &mut self.preferences.agent_modules;
        if found
            && check.is_ready()
            && let Some(why) = sign_in_unverified
                .map(str::trim)
                .filter(|why| !why.is_empty())
        {
            let version = check.version().unwrap_or_default().to_owned();
            let kept = modules.kept_sign_outs.get(slug) != Some(&check);
            modules.kept_sign_outs.insert(slug.to_owned(), check);
            let signed_out = AgentModuleCheck::SignedOut {
                version,
                reason: Some(why.to_owned()),
            };
            return modules.record_check(slug, signed_out) | kept;
        }
        let settled = modules.kept_sign_outs.remove(slug).is_some();
        modules.record_check(slug, check) | settled
    }

    /// Whether a session or turn found `provider` signed out and no check has settled it: none
    /// has answered since (BRUK-125), or the one that did couldn't tell (BRUK-157).
    pub(crate) fn sign_out_found(&self, provider: impl AsRef<str>) -> bool {
        self.unchecked_sign_outs.contains(provider.as_ref())
            || self.account_sign_out_kept(provider.as_ref())
    }

    /// Whether a sign-out a session or turn found stands because `provider`'s check couldn't tell
    /// whether its login works (BRUK-157), until people try again.
    pub(crate) fn account_sign_out_kept(&self, provider: &str) -> bool {
        self.preferences
            .agent_modules
            .kept_sign_outs
            .contains_key(provider)
    }

    /// Settles a sign-out a session or turn found that `provider`'s check couldn't (BRUK-157), as
    /// people try again or sign in again: its last check is what that check found. Says whether
    /// there was one, so it is saved.
    pub(crate) fn settle_kept_sign_out(&mut self, provider: impl AsRef<str>) -> bool {
        let slug = provider.as_ref();
        let Some(check) = self.preferences.agent_modules.kept_sign_outs.remove(slug) else {
            return false;
        };
        self.unchecked_sign_outs.remove(slug);
        self.preferences.agent_modules.record_check(slug, check);
        true
    }
}

/// Lets `provider` be tried again after a sign-out a session or turn found that its check
/// couldn't settle (BRUK-157): Retry Step, Try Again in a chat or on a held-back workflow, and a
/// sign-in on its page. Says whether there was one.
pub(crate) fn settle_kept_account_sign_out(provider: &str) -> bool {
    if !core().with_untracked(|s| s.account_sign_out_kept(provider)) {
        return false;
    }
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    if core.settle_kept_sign_out(provider) {
                        core.persist_preferences(prefs_window, secrets);
                    }
                })
            })
        })
    });
    log::info!(
        target: "bruk::modules",
        "agent.kept_sign_out_settled agent={}",
        provider.split(':').next().unwrap_or_default()
    );
    true
}

/// Try Again on the banner of a workflow held back for a sign-out a session or turn found, which
/// `provider`'s check couldn't settle (BRUK-157): the agent is tried again by the next run, chat
/// or step that reaches it.
pub fn try_agent_again(provider: &AgentProviderId) {
    if let Some(id) = core().with_untracked(|s| {
        s.preferences
            .default_agent_account_id(provider)
            .map(str::to_owned)
    }) {
        settle_kept_account_sign_out(&id);
    }
}

/// Checks whether the agent is installed and signed in because the user asked (Check Again, or
/// Test): the page says what the check found, and the result is saved.
pub fn check_agent_module_status(provider: &AccountRef) {
    check_status(provider, true);
}

/// Checks an agent at launch through its module, as soon as the module host has started. It
/// waits up to [`factory_modules::HOST_START_LIMIT`], as runs and chats do.
pub(crate) fn check_agent_module_on_launch(provider: &AccountRef) {
    if !matches!(host_for(provider.provider()), Err(Unavailable::Starting(_))) {
        check_status(provider, false);
        return;
    }
    let provider = provider.clone();
    when_module_host_ready(move |started| match started {
        // The agent's row says why it wasn't checked.
        Err(err @ HostWaitError::TimedOut(_)) => record_check(
            &provider,
            AgentModuleCheck::CheckFailed {
                message: err.to_string(),
            },
            Offered::default(),
            false,
        ),
        // Checked now, or waiting again for the host of a Bruk folder opened meanwhile.
        _ => check_agent_module_on_launch(&provider),
    });
}

fn check_status(provider: &AccountRef, explicit: bool) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_CHECK: AtomicU64 = AtomicU64::new(1);
    if !exists(provider) {
        return;
    }
    let host = match host_for(provider.provider()) {
        Ok(host) => host,
        Err(Unavailable::Missing(reason)) => {
            record_check(
                provider,
                AgentModuleCheck::CheckFailed { message: reason },
                Offered::default(),
                explicit,
            );
            if explicit {
                load_agent_module_page(provider);
            }
            return;
        }
        // The page waits for the host and says so.
        Err(Unavailable::Starting(_)) => {
            if explicit {
                load_agent_module_page(provider);
            }
            return;
        }
    };
    let request = NEXT_CHECK.fetch_add(1, Ordering::Relaxed);
    update_page(provider, |page| {
        page.requested_check = request;
        page.checking_status = true;
        if explicit {
            page.explicit_check = true;
            page.error = None;
            page.feedback = None;
        }
    });
    // A forget Reset Settings left for when the agent's module loads goes first, so no check
    // finds it signed in with what it was to forget.
    let forget_first = forget_pending(provider);
    let descriptor = host
        .agent(provider.provider().as_str())
        .map(|a| a.descriptor);
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: checking its status", id.provider().as_str()),
        move || {
            let slug = id.id();
            let forgot = forget_first.then(|| host.forget_secrets(slug));
            let (answer, answered) = mpsc::channel();
            let status = match host.refresh_status(slug, move |status| drop(answer.send(status))) {
                Ok(_) => answered.recv().ok(),
                Err(err) => Some(Err(err)),
            };
            // The effort levels it offers, for the agent's pickers: as its check listed them, or
            // else as its settings page does (BRUK-98, BRUK-138).
            let efforts = match &status {
                Some(Ok(status)) if !status.available_efforts.is_empty() => {
                    Some(status.available_efforts.clone())
                }
                Some(Ok(_)) => host
                    .settings_schema(slug)
                    .ok()
                    .map(|schema| effort_choices(&schema)),
                _ => None,
            };
            (status, efforts, forgot)
        },
        move |answer| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let (status, efforts, forgot) =
                answer.unwrap_or_else(|panicked| (Some(Err(panicked_call(panicked))), None, None));
            if let Some(forgot) = forgot {
                settle_pending_forget(&provider, forgot);
            }
            if page_untracked(&provider).requested_check != request {
                return;
            }
            if let Some(status) = status {
                let ownership = status
                    .as_ref()
                    .ok()
                    .zip(descriptor.as_ref())
                    .map(|(status, descriptor)| descriptor.login_ownership(&status.auth))
                    .unwrap_or_default();
                apply_status(&provider, status, efforts, ownership);
            } else {
                // A session may have verified this login while the UI was
                // waiting. The host suppresses our stale callback and sends
                // its newer answer only to that session. Ask again so the
                // page and cached launch policy can settle too.
                check_status(&provider, false);
            }
        },
    );
}

/// Shows a check's answer on the page, saying what it found when the user asked for it, and keeps
/// it for the agent's row, with the models and effort levels it listed.
fn apply_status(
    provider: &AccountRef,
    status: Result<AgentStatus, HostError>,
    efforts: Option<Vec<SelectChoice>>,
    ownership: LoginOwnership,
) {
    let check = module_check(&status);
    let unverified = status
        .as_ref()
        .ok()
        .and_then(|status| status.sign_in_unverified.clone());
    // A sign-in the module can't vouch for leaves a sign-out a session found standing (BRUK-157).
    let keeps_sign_out = unverified.is_some()
        && check.is_ready()
        && core().with_untracked(|s| s.sign_out_found(provider.id()));
    let mut explicit = false;
    update_page(provider, |page| {
        page.checking_status = false;
        explicit = std::mem::take(&mut page.explicit_check);
        let name = page.name(provider.provider());
        match &status {
            Ok(status) => {
                if explicit && keeps_sign_out {
                    page.error = Some(kept_sign_out_feedback(&name, status));
                } else if explicit {
                    match check_feedback(&name, status) {
                        Ok(feedback) => page.feedback = Some(feedback),
                        Err(error) => page.error = Some(error),
                    }
                }
                page.status = Some(status.clone());
            }
            Err(err) => page.error = Some(format!("Bruk couldn't check the agent's status: {err}")),
        }
    });
    let models = status
        .as_ref()
        .ok()
        .map(|status| model_options(&status.available_models));
    record_check(
        provider,
        check,
        Offered {
            models,
            efforts,
            unverified,
            ownership,
        },
        explicit,
    );
}

/// What a check the user asked for says when the agent reports a sign-in its module can't vouch
/// for, while a sign-out a step or chat found stands for it (BRUK-157).
fn kept_sign_out_feedback(name: &str, status: &AgentStatus) -> String {
    let why = status
        .sign_in_unverified
        .as_deref()
        .map(|why| format!(" {}.", why.trim().trim_end_matches('.')))
        .unwrap_or_default();
    format!(
        "{name} says it\u{2019}s signed in, but it can\u{2019}t tell whether its login works until it uses it, and a step or chat found it refused.{why} Once that\u{2019}s fixed, Retry Step, or Try Again in the chat."
    )
}

/// The models and effort levels a check found the agent offers, for its pickers; `None` keeps
/// what the pickers have.
#[derive(Default)]
struct Offered {
    ownership: LoginOwnership,
    models: Option<Vec<ClaudeModelOption>>,
    efforts: Option<Vec<SelectChoice>>,
    /// The module couldn't ask the agent's provider whether the login works, and what to do when
    /// it refuses it ([`AgentStatus::sign_in_unverified`]).
    unverified: Option<String>,
}

/// What a check the user asked for says it found: feedback when the agent can run, an error when
/// it can't.
fn check_feedback(name: &str, status: &AgentStatus) -> Result<String, String> {
    let Some(version) = status.install.usable_version() else {
        return Err(match &status.install {
            InstallStatus::Installing { .. } => format!("{name} is still installing."),
            InstallStatus::Error { message, .. } => message.clone(),
            _ => format!("{name} isn\u{2019}t installed."),
        });
    };
    Ok(match &status.auth {
        AuthStatus::SignedIn {
            account_label: Some(account),
            ..
        } => format!("Verified {name} {version}, signed in as {account}."),
        AuthStatus::SignedIn { .. } => format!("Verified {name} {version}, signed in."),
        AuthStatus::SignedOut {
            reason: Some(reason),
            ..
        } => format!("Found {name} {version}, but it needs signing in. {reason}"),
        AuthStatus::SignedOut { .. } => {
            format!("Found {name} {version}, but it isn\u{2019}t signed in.")
        }
        AuthStatus::Unknown { reason, .. } => format!("Found {name} {version}. {reason}"),
        _ => format!("Found {name} {version}."),
    })
}

/// What a check found, as Preferences keeps it.
fn module_check(status: &Result<AgentStatus, HostError>) -> AgentModuleCheck {
    let status = match status {
        Ok(status) => status,
        Err(err) => {
            return AgentModuleCheck::CheckFailed {
                message: err.to_string(),
            };
        }
    };
    let Some(version) = status.install.usable_version().map(str::to_owned) else {
        return match &status.install {
            InstallStatus::Installing { .. } => AgentModuleCheck::Installing,
            InstallStatus::Error { message, .. } => AgentModuleCheck::InstallFailed {
                message: message.clone(),
            },
            _ => AgentModuleCheck::NotInstalled,
        };
    };
    match &status.auth {
        AuthStatus::SignedIn {
            account_label,
            plan,
            ..
        } => AgentModuleCheck::Ready {
            version,
            account: account_label.clone(),
            plan: plan.clone(),
        },
        AuthStatus::SignedOut { reason, .. } => AgentModuleCheck::SignedOut {
            version,
            reason: reason.clone(),
        },
        _ => AgentModuleCheck::SignInUnknown { version },
    }
}

/// The models a module listed, as the model pickers take them.
fn model_options(models: &[SelectChoice]) -> Vec<ClaudeModelOption> {
    models
        .iter()
        .map(|model| ClaudeModelOption {
            value: model.value.clone(),
            resolved_model: model.value.clone(),
            display_name: model.label.clone(),
            description: model.description.clone().unwrap_or_default(),
        })
        .collect()
}

/// Keeps what a check found in Preferences, for the agent's row and the next launch, and puts the
/// models and effort levels the module listed, as the agent's sessions offer them, in the agent's
/// pickers, which Validate and running steps check subagents' models against too (BRUK-138). It
/// is saved, the lists with it, when it changed, and after every check the user asked for. Then it
/// says the check landed to this Bruk's subscribers ([`AppEvent::AgentCheckLanded`]), whether it
/// changed anything or not.
fn record_check(provider: &AccountRef, check: AgentModuleCheck, offered: Offered, explicit: bool) {
    if !exists(provider) {
        return;
    }
    let slug = provider.id();
    let Offered {
        models,
        efforts,
        unverified,
        ownership,
    } = offered;
    let differs = core().with_untracked(|s| {
        let prefs = &s.preferences;
        let account = prefs.agent_account(slug);
        // It settles a sign-out a session or turn found, or keeps it, whatever it found.
        s.sign_out_found(slug)
            || account.is_some_and(|a| a.login_ownership != ownership)
            || prefs.agent_modules.last_check(slug) != Some(&check)
            || models.as_ref().is_some_and(|models| {
                account.is_some_and(|account| &account.available_models != models)
            })
            || efforts.as_ref().is_some_and(|efforts| {
                account.is_some_and(|account| &account.available_efforts != efforts)
            })
    });
    let landed = AppEvent::AgentCheckLanded {
        agent: provider.provider().clone(),
        status: check.clone(),
    };
    if !differs && !explicit {
        publish(landed);
        return;
    }
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let mut changed = core.note_agent_check(slug, check, unverified.as_deref());
                    changed |= core
                        .preferences
                        .update_account_catalog(slug, ownership, models, efforts);
                    if changed || explicit {
                        core.persist_preferences(prefs_window, secrets);
                    }
                })
            })
        })
    });
    publish(landed);
}

fn reload_schema(provider: &AccountRef) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: reading its settings again", id.id()),
        move || {
            (
                host.settings_schema(id.id()),
                host.settings(id.id(), SettingsScope::Global),
            )
        },
        move |answer| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let (schema, values) = answer.unwrap_or_else(|panicked| {
                (Err(panicked_call(panicked)), Err(panicked_call(panicked)))
            });
            update_page(provider, |page| {
                match schema {
                    Ok(schema) => page.schema = Some(schema),
                    Err(err) => {
                        page.error = Some(format!("Bruk couldn't read the settings page: {err}"))
                    }
                }
                if let Ok(values) = values {
                    page.values = values;
                }
            });
        },
    );
}

/// This Bruk's saves of agents' settings pages, by agent.
#[derive(Clone, Default)]
struct PageSaves(Arc<SettingsSaves<String>>);

fn page_saves() -> Arc<SettingsSaves<String>> {
    global::<PageSaves>().with_untracked(|saves| Arc::clone(&saves.0))
}

/// Sets one field on `provider`'s page, or clears it back to its default with `None`, and saves
/// the page. A value that doesn't fit its field isn't saved; the page lists the problem instead.
/// Only what changed is checked, here and by the host, so a value saved earlier that its field no
/// longer offers stays as it is, with a hint ([`AgentModulePage::hints`], BRUK-158).
pub fn set_agent_module_setting(
    provider: &AccountRef,
    field_id: &str,
    change: crate::SettingChange,
) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let page = page_untracked(provider);
    let Some(schema) = page.schema.as_ref() else {
        return;
    };
    let mut values = page.values.clone();
    let pick = match change.apply(schema, field_id, &mut values) {
        Ok(pick) => pick,
        Err(problems) => {
            update_page(provider, |page| {
                page.problems.retain(|problem| problem.field != field_id);
                page.problems.extend(problems);
            });
            return;
        }
    };
    let Some(owner) = host.agent(provider.provider().as_str()) else {
        return;
    };
    let pick = pick.map(|pick| {
        pick.for_module(
            &host,
            owner.module_id,
            SettingsScope::Global,
            &format!("provider/{}", provider.id()),
        )
    });

    update_page(provider, |page| {
        page.problems.retain(|problem| problem.field != field_id);
        page.values = values.clone();
        page.error = None;
    });
    let saves = page_saves();
    let key = provider.id().to_owned();
    saves.queue(key.clone(), values, pick);
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        "an agent's page: saving a setting",
        move || {
            saves.save_newest(&key, |pending| {
                pending.save(&host, |values| {
                    host.save_settings(&key, SettingsScope::Global, values)
                })
            })
        },
        move |saved| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let saved = host_answer(saved);
            let ok = saved.is_ok();
            update_page(provider, |page| match saved {
                Ok(()) => {}
                Err(HostError::InvalidSettings(problems)) => page.problems = problems,
                Err(err) => page.error = Some(format!("Bruk couldn't save the settings: {err}")),
            });
            // A setting can change whether the agent can run (a pinned version, a gateway).
            if ok {
                check_status(provider, false);
            }
        },
    );
}

/// Runs one of the page's action buttons, with the values on the page.
pub fn run_agent_module_action(provider: &AccountRef, action_id: &str) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let page = page_untracked(provider);
    if page.action_running.is_some() {
        return;
    }
    let Some(schema) = page.schema.as_ref() else {
        return;
    };
    let values = schema.resolve(&page.values);
    let action_id = action_id.to_owned();
    update_page(provider, |page| {
        page.action_running = Some(action_id.clone());
        page.error = None;
        page.feedback = None;
    });
    let id = provider.id().to_owned();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    let saves = page_saves();
    run_in_background(
        "an agent's page: running a setting action",
        move || {
            saves.wait_for(&id);
            host.invoke_setting_action(&id, &action_id, &values)
        },
        move |outcome| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let outcome = host_answer(outcome);
            update_page(provider, |page| {
                page.action_running = None;
                if let Err(err) = &outcome {
                    page.error = Some(err.to_string());
                }
            });
            match outcome {
                Ok(SettingActionOutcome::RefreshSchema) => reload_schema(provider),
                Ok(SettingActionOutcome::RefreshStatus) => check_status(provider, false),
                _ => {}
            }
        },
    );
}

/// What a long call on a worker thread has reported, read from the UI thread while it runs.
struct Followed<T> {
    progress: Mutex<Option<ProgressReport>>,
    result: Mutex<Option<Result<T, WorkerPanicked>>>,
    /// Wakes [`follow`] on the UI thread to show what changed.
    changed: ThreadChannelTx<()>,
}

impl<T> Followed<T> {
    /// What a call reports, and what [`follow`] waits on to show it, each report on its way to
    /// the window in this Bruk's work in flight under `label`. Call it on the UI thread.
    fn new(label: impl Into<String>) -> (Arc<Self>, ThreadChannelRx<()>) {
        let (changed, changes) = thread_channel(label);
        let followed = Arc::new(Self {
            progress: Mutex::new(None),
            result: Mutex::new(None),
            changed,
        });
        (followed, changes)
    }

    /// Wakes [`follow`] on the UI thread to show what changed.
    fn wake(&self) {
        self.changed.send(());
    }

    fn take_result(&self) -> Option<Result<T, WorkerPanicked>> {
        self.result
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn progress(&self) -> Option<ProgressReport> {
        self.progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

struct FollowedProgress<T>(Arc<Followed<T>>);

impl<T: Send> ProgressSink for FollowedProgress<T> {
    fn report(&self, report: ProgressReport) {
        *self
            .0
            .progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(report);
        self.0.wake();
    }
}

/// Runs `work` on a worker thread, calls `tick` on the UI thread each time it reports something
/// ([`Followed::wake`]) while it runs, and, with `countdown`, every [`COUNTDOWN_EVERY`] too, for
/// the time left that the page shows. Then `done` with its answer, or with [`WorkerPanicked`] if
/// the work panicked, so the install or sign-in the page shows ends either way.
///
/// `activity` is the work in this Bruk's work in flight until `done` has returned: busy for an
/// install, parked for a sign-in, which waits for a person in the browser. A wait outside the app
/// on the worker thread ([`crate::wait_outside`], a test's fake holding it) parks it too. What
/// the work reports, its answer included, is busy on its way to the window ([`Followed::new`]).
#[allow(clippy::too_many_arguments)]
fn follow<T: Send + 'static>(
    followed: Arc<Followed<T>>,
    changes: ThreadChannelRx<()>,
    countdown: bool,
    activity: Activity,
    work: impl FnOnce() -> T + Send + 'static,
    tick: impl Fn(&Followed<T>) + 'static,
    done: impl FnOnce(Result<T, WorkerPanicked>) + 'static,
) {
    let worker = followed.clone();
    let mark = activity.mark();
    let spawned = std::thread::Builder::new()
        .name("bruk-agent-page".to_owned())
        .spawn(move || {
            let _here = mark.enter();
            let result = catch_worker_panic(work);
            *worker.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            worker.wake();
        });
    if let Err(err) = spawned {
        log::warn!(target: "bruk::modules", "agent_page.worker_failed error={err}");
        return;
    }
    Owner::detached().run(|| {
        spawn(async move {
            let _activity = activity;
            loop {
                // What woke it stays on its way to the window until it has been shown.
                let _landing = if countdown {
                    changed_within(&changes, COUNTDOWN_EVERY).await
                } else {
                    changes.next_batch().await.map(|(_, landing)| landing)
                };
                tick(&followed);
                if let Some(result) = followed.take_result() {
                    done(result);
                    return;
                }
            }
        });
    });
}

/// Waits for something sent on `changes`, giving its [`Landing`], or for `limit` on the engine's
/// clock, whichever comes first.
async fn changed_within(changes: &ThreadChannelRx<()>, limit: Duration) -> Option<Landing<()>> {
    let mut changed = pin!(changes.next_batch());
    let mut passed = pin!(timer(limit));
    std::future::poll_fn(|cx| {
        if let Poll::Ready(sent) = changed.as_mut().poll(cx) {
            Poll::Ready(sent.map(|(_, landing)| landing))
        } else if passed.as_mut().poll(cx).is_ready() {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    })
    .await
}

/// The install, update or update check running for each of this Bruk's agents, to cancel it. Each
/// Bruk open in the process (tests open several) keeps its own, so Stop reaches only its own.
#[derive(Clone, Default)]
struct Installs(Arc<Mutex<BTreeMap<String, CancelToken>>>);

/// This Bruk's installs running ([`Installs`]). Call it on the UI thread.
fn installs() -> Arc<Mutex<BTreeMap<String, CancelToken>>> {
    global::<Installs>().with_untracked(|installs| Arc::clone(&installs.0))
}

/// Installs or updates the agent, or checks for an update, following its progress.
pub fn install_agent_module(provider: &AccountRef, request: InstallRequest) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    if installing(provider.provider()) {
        return;
    }
    let checking = matches!(request, InstallRequest::CheckForUpdate);
    let chosen = matches!(request, InstallRequest::InstallVersion { .. });
    update_page(provider, |page| {
        page.install = Some(InstallActivity {
            checking,
            progress: None,
            stopping: false,
        });
        page.error = None;
        page.feedback = None;
    });
    let cancel = CancelToken::new();
    let installs = installs();
    installs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(provider.provider().as_str().to_owned(), cancel.clone());
    let doing = if checking {
        "checking for an update"
    } else {
        "installing it"
    };
    let (followed, changes) = Followed::new(format!(
        "{}'s page: what {doing} reports, on its way",
        provider.provider().as_str()
    ));
    let installing =
        work_in_flight().start(format!("{}'s page: {doing}", provider.provider().as_str()));
    let sink = FollowedProgress(followed.clone());
    let id = provider.clone();
    let ticking = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let progress_revision = revision.clone();
    let provider = provider.clone();
    follow(
        followed,
        changes,
        false,
        installing,
        move || host.install_or_update(id.provider().as_str(), request, &sink, &cancel),
        move |followed| {
            if !progress_revision.current() {
                return;
            }
            let progress = followed.progress();
            update_page(&ticking, |page| {
                if let Some(install) = page.install.as_mut() {
                    install.progress = progress;
                }
            });
        },
        move |result| {
            if !revision.current() {
                return;
            }
            let provider = &provider;
            let result = host_answer(result);
            installs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(provider.provider().as_str());
            update_page(provider, |page| {
                page.install = None;
                let name = page.name(provider.provider());
                match result {
                    Ok(install) => {
                        page.feedback = Some(match (&install, checking) {
                            // Any newer version is held back, which the page says above.
                            (InstallStatus::Installed { version, .. }, _) if chosen => format!(
                                "{name} {version} is installed. Bruk keeps it there until you let it update."
                            ),
                            (
                                InstallStatus::Installed {
                                    available_update: Some(update),
                                    ..
                                },
                                _,
                            ) => {
                                format!("{name} {update} is available.")
                            }
                            (InstallStatus::Installed { version, .. }, true) => {
                                format!("{name} {version} is the newest version.")
                            }
                            (InstallStatus::Installed { version, .. }, false) => {
                                format!("{name} {version} is installed.")
                            }
                            _ => String::new(),
                        })
                        .filter(|feedback| !feedback.is_empty());
                        if let InstallStatus::Error { message, .. } = &install {
                            page.error = Some(message.clone());
                        }
                        if let Some(status) = page.status.as_mut() {
                            status.install = install;
                        }
                    }
                    Err(err) if err.is_cancelled() => {
                        page.feedback = Some(if checking {
                            "Stopped checking for updates.".to_owned()
                        } else {
                            format!("Stopped installing {name}.")
                        });
                    }
                    Err(err) => page.error = Some(err.to_string()),
                }
            });
            refresh_agent_module_status(provider.provider());
        },
    );
}

/// Stops the agent's install, update or update check.
pub fn cancel_agent_module_install(provider: &AccountRef) {
    let token = installs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(provider.provider().as_str())
        .cloned();
    if let Some(token) = token {
        token.cancel();
        pages().update(|p| {
            for (id, page) in &mut p.0 {
                if id.split(':').next() == Some(provider.provider().as_str())
                    && let Some(install) = &mut page.install
                {
                    install.stopping = true;
                }
            }
        });
    }
}

/// Keeps the agent at `version`, or lets it update again with `None`.
pub fn pin_agent_module_version(provider: &AccountRef, version: Option<String>) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: pinning its version", id.provider().as_str()),
        move || host.pin_version(id.provider().as_str(), version),
        move |result| {
            if !revision.current() {
                return;
            }
            apply_install_change(&provider, host_answer(result));
            refresh_agent_module_status(provider.provider());
        },
    );
}

/// Goes back to the version installed before the last update.
pub fn rollback_agent_module_version(provider: &AccountRef) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: rolling it back", id.provider().as_str()),
        move || host.rollback_version(id.provider().as_str()),
        move |result| {
            if !revision.current() {
                return;
            }
            apply_install_change(&provider, host_answer(result));
            refresh_agent_module_status(provider.provider());
        },
    );
}

fn apply_install_change(provider: &AccountRef, result: Result<InstallStatus, HostError>) {
    update_page(provider, |page| match result {
        Ok(install) => {
            page.error = None;
            if let Some(status) = page.status.as_mut() {
                status.install = install;
            }
        }
        Err(err) => page.error = Some(err.to_string()),
    });
}

/// The pages a Bruk's sign-ins asked to have opened, waiting for its UI thread to open them, and
/// what wakes each of its sign-ins being followed ([`follow`]) to open them there. Each Bruk open
/// in the process (tests open several) has its own, so a page opens in the Bruk whose sign-in asked
/// for it.
#[derive(Default)]
struct SignInPages {
    waiting: Mutex<Vec<String>>,
    followed: Mutex<Vec<ThreadChannelTx<()>>>,
}

impl SignInPages {
    /// Keeps `url` for the UI thread to open, and wakes the sign-ins being followed to open it
    /// there at once.
    fn ask_to_open(&self, url: &str) {
        self.waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(url.to_owned());
        for sign_in in self
            .followed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            sign_in.send(());
        }
    }

    /// Has the pages a sign-in asks to have opened wake the sign-in that `changed` wakes, while it
    /// is followed: until the receiver of `changed` goes.
    fn follow(&self, changed: &ThreadChannelTx<()>) {
        let mut followed = self.followed.lock().unwrap_or_else(PoisonError::into_inner);
        followed.retain(|sign_in| !sign_in.is_closed());
        followed.push(changed.clone());
    }

    /// The pages waiting to be opened, which are no longer waiting.
    fn take_waiting(&self) -> Vec<String> {
        std::mem::take(&mut *self.waiting.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Clone, Default)]
struct SignInPagesSlot(Arc<SignInPages>);

/// This Bruk's sign-in pages ([`SignInPages`]). Call it on the UI thread.
fn sign_in_pages() -> Arc<SignInPages> {
    global::<SignInPagesSlot>().with_untracked(|pages| Arc::clone(&pages.0))
}

/// What this Bruk's module host opens sign-in pages with: Bruk's UI, through the same call as
/// every other link Bruk opens. The host has already checked the URL and opens each page once. The
/// page waits for this Bruk's UI thread, which its sign-ins being followed are woken to open it on
/// at once. Call it on the UI thread; the host calls what it returns from threads of its own.
pub(crate) fn browser_opener() -> Arc<dyn BrowserOpener> {
    opening_in(sign_in_pages())
}

/// The browser opener that keeps the pages to open in `pages` ([`browser_opener`]).
fn opening_in(pages: Arc<SignInPages>) -> Arc<dyn BrowserOpener> {
    Arc::new(move |url: &str| -> Result<(), String> {
        pages.ask_to_open(url);
        Ok(())
    })
}

/// Has the pages this Bruk's sign-ins ask to have opened wake the sign-in that `changed` wakes,
/// while it is followed ([`SignInPages::follow`]).
fn open_pages_for(changed: &ThreadChannelTx<()>) {
    sign_in_pages().follow(changed);
}

fn open_pages_waiting() {
    for url in sign_in_pages().take_waiting() {
        crate::shell::open_external_url(url, "agent_sign_in");
    }
}

/// Whether a sign-in page may be opened from its page: `https`, or `http` to this Mac.
pub fn is_openable_sign_in_url(url: &str) -> bool {
    let authority = |rest: &str| {
        rest.split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .to_owned()
    };
    if let Some(rest) = url.strip_prefix("https://") {
        let authority = authority(rest);
        return !authority.is_empty() && !authority.contains('@');
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = authority(rest);
    let host = match authority
        .strip_prefix('[')
        .and_then(|inner| inner.find(']'))
    {
        Some(end) => &authority[..end + 2],
        None => authority.split(':').next().unwrap_or_default(),
    };
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Opens a sign-in page again (the page's Open button).
pub fn open_agent_module_sign_in_url(url: &str) {
    if is_openable_sign_in_url(url) {
        crate::shell::open_external_url(url.to_owned(), "agent_sign_in");
    }
}

/// Signs in with one of the methods the agent offers. `secret` is what was typed for an API-key
/// method; it goes straight to the module and isn't kept.
pub fn sign_in_agent_module(provider: &AccountRef, method_id: &str, secret: Option<String>) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    let page = page_untracked(provider);
    if page.sign_in.is_some() {
        return;
    }
    let method = page
        .status
        .as_ref()
        .and_then(|status| {
            status
                .auth
                .methods()
                .iter()
                .find(|method| method.id == method_id)
        })
        .cloned();
    let mut request = SignInRequest::new(method_id);
    if let Some(secret) = secret {
        if secret.trim().is_empty() {
            update_page(provider, |page| {
                page.error = Some("Enter the key to sign in with.".to_owned());
            });
            return;
        }
        request = request.with_secret_input(SecretString::new(secret.trim()));
    }
    let timeout = request.timeout();
    update_page(provider, |page| {
        page.sign_in = Some(SignInActivity {
            method_id: method_id.to_owned(),
            method_label: method
                .as_ref()
                .map_or_else(|| method_id.to_owned(), |method| method.label.clone()),
            kind: method.as_ref().map(|method| method.kind),
            url: None,
            device_code: None,
            message: None,
            seconds_left: timeout.as_secs(),
            stopping: false,
        });
        page.error = None;
        page.feedback = None;
    });
    let watcher = host.clone();
    let (followed, changes) = Followed::new(format!(
        "{}'s page: what signing in reports, on its way",
        provider.id()
    ));
    // Each page the sign-in asks to have opened, and each thing it shows, wakes it.
    open_pages_for(&followed.changed);
    // It waits for a person in the browser: parked, until what it reports is on its way.
    let signing_in = work_in_flight().start_parked(format!(
        "{}'s page: signing in, waiting for the browser",
        provider.id()
    ));
    let events = followed.clone();
    let id = provider.clone();
    let ticking = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let progress_revision = revision.clone();
    let provider = provider.clone();
    follow(
        followed,
        changes,
        true,
        signing_in,
        move || {
            host.sign_in(
                id.id(),
                request,
                &|_: AuthEvent| events.wake(),
                &CancelToken::new(),
            )
        },
        move |_| {
            if !progress_revision.current() || !exists(&ticking) {
                return;
            }
            open_pages_waiting();
            let progress = watcher.sign_in_progress(ticking.id());
            update_page(&ticking, |page| {
                if let (Some(activity), Some(progress)) = (page.sign_in.as_mut(), &progress) {
                    activity.update_from(progress);
                }
            });
        },
        move |result| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let result = host_answer(result);
            open_pages_waiting();
            let mut signed_in = false;
            let mut check_again = false;
            update_page(provider, |page| {
                page.sign_in = None;
                let name = page.name(provider.provider());
                match result {
                    Ok(auth) => {
                        match &auth {
                            AuthStatus::SignedIn { account_label, .. } => {
                                signed_in = true;
                                page.feedback = Some(match account_label {
                                    Some(account) => format!("Signed in to {name} as {account}."),
                                    None => format!("Signed in to {name}."),
                                });
                            }
                            AuthStatus::Unknown { .. } => {
                                // A provider can attach an existing CLI account without a new
                                // sign-in. Check again to replace a previous signed-out result.
                                check_again = true;
                                page.feedback = Some(format!(
                                    "{name} will check this login when you start a run or chat."
                                ));
                            }
                            _ => {
                                page.error = Some(format!(
                                    "The sign-in finished, but {name} still isn't signed in."
                                ))
                            }
                        }
                        if let Some(status) = page.status.as_mut() {
                            status.auth = auth;
                        }
                    }
                    Err(err) if err.is_cancelled() => {
                        page.feedback = Some("Sign-in cancelled.".to_owned());
                    }
                    Err(err) if is_timeout(&err) => {
                        page.error = Some(format!(
                            "Signing in to {name} took too long, so Bruk stopped waiting. Try again."
                        ));
                    }
                    Err(err) => page.error = Some(format!("Couldn't sign in: {err}")),
                }
            });
            if signed_in {
                // Signed in again: a sign-out a step or chat found that the check couldn't
                // settle goes (BRUK-157).
                settle_kept_account_sign_out(provider.id());
            }
            if signed_in || check_again {
                check_status(provider, false);
            }
        },
    );
}

/// Whether a sign-in stopped because it took too long, as the host or the module reports it.
fn is_timeout(err: &HostError) -> bool {
    matches!(
        err,
        HostError::Agent(AgentError::Timeout { .. })
            | HostError::Module(ModuleError::Agent {
                error: AgentError::Timeout { .. }
            })
    )
}

/// Cancels the agent's sign-in (the page's Cancel).
pub fn cancel_agent_module_sign_in(provider: &AccountRef) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    if host.cancel_sign_in(provider.id()) {
        update_page(provider, |page| {
            if let Some(activity) = page.sign_in.as_mut() {
                activity.stopping = true;
            }
        });
    }
}

/// Signs the agent out.
pub fn sign_out_agent_module(provider: &AccountRef) {
    let Ok(host) = host_for(provider.provider()) else {
        return;
    };
    if page_untracked(provider).signing_out {
        return;
    }
    update_page(provider, |page| {
        page.signing_out = true;
        page.error = None;
        page.feedback = None;
    });
    let id = provider.clone();
    let revision = ProviderRevision::capture(&host, provider.provider());
    let provider = provider.clone();
    run_in_background(
        format!("{}'s page: signing it out", id.id()),
        move || host.sign_out(id.id()),
        move |result| {
            if !revision.current() || !exists(&provider) {
                return;
            }
            let provider = &provider;
            let result = host_answer(result);
            update_page(provider, |page| {
                page.signing_out = false;
                let name = page.name(provider.provider());
                match result {
                    Ok(auth) => {
                        page.feedback = Some(format!("Signed out of {name}."));
                        if let Some(status) = page.status.as_mut() {
                            status.auth = auth;
                        }
                    }
                    Err(err) => page.error = Some(format!("Couldn't sign out: {err}")),
                }
            });
            check_status(provider, false);
        },
    );
}

/// Every agent the modules that are on provide, with what removing it deletes as its module says
/// it ([`AgentDescriptor::removal_note`], empty when it keeps nothing), for Reset Settings,
/// which takes every agent off the list. None in Demo Mode, or while the module host isn't up.
pub(crate) fn agents_to_forget() -> Vec<(AgentProviderId, String)> {
    if core().with_untracked(|s| s.demo_mode) {
        return Vec::new();
    }
    let HostState::Ready(host) = module_host_slot().state() else {
        return Vec::new();
    };
    host.agents()
        .into_iter()
        .map(|agent| (agent.descriptor.id, agent.descriptor.removal_note))
        .collect()
}

/// The agents of the modules that are turned off, or of every module the host loads while it
/// hasn't started: Reset Settings leaves their modules to forget what they keep for them once
/// they load ([`forget_agent_secrets`], BRUK-157). None in Demo Mode.
pub(crate) fn agents_to_forget_later() -> Vec<AgentProviderId> {
    if core().with_untracked(|s| s.demo_mode) {
        return Vec::new();
    }
    match module_host_slot().state() {
        HostState::Ready(host) => {
            let mut agents: Vec<AgentProviderId> = Vec::new();
            for module in host.module_infos().into_iter().filter(|info| !info.enabled) {
                for agent in module.manifest.contributions.agent_providers {
                    if !agents.contains(&agent) && !host.provides(agent.as_str()) {
                        agents.push(agent);
                    }
                }
            }
            agents
        }
        _ => agents_provided_by(&modules_to_load()),
    }
}

/// Has their modules delete the secrets they keep for `providers`, such as Claude's API key
/// ([`ModuleHost::forget_secrets`]), each on a worker thread, so an agent added again isn't
/// signed in with them: an agent's when it's removed, and every agent's when Settings are
/// reset. An agent whose module is turned off, or hasn't loaded yet, gets a pending forget, kept
/// with Preferences, which its module does as soon as it loads ([`forget_pending_agent_secrets`])
/// and before any check of the agent (BRUK-157). Nothing is deleted in Demo Mode. A secret a
/// module couldn't delete (the Keychain was locked, say) is shown on Preferences.
pub(crate) fn forget_agent_secrets(providers: Vec<AccountRef>) {
    if providers.is_empty() || core().with_untracked(|s| s.demo_mode) {
        return;
    }
    let host = match module_host_slot().state() {
        HostState::Ready(host) => Some(host),
        _ => None,
    };
    let (now, later): (Vec<_>, Vec<_>) = providers.into_iter().partition(|provider| {
        host.as_ref()
            .is_some_and(|host| host.provides(provider.provider().as_str()))
    });
    if !later.is_empty() {
        log::info!(
            target: "bruk::modules",
            "agent.secrets_forget_pending count={}", later.len()
        );
        set_forget_pending(&later, true);
    }
    if let Some(host) = host {
        forget_in_background(&host, now);
    }
}

/// Has the modules that are on delete the secrets they keep for the agents whose forget waits for
/// them ([`forget_agent_secrets`]): once the module host has started, and when a module is turned
/// on. A check of one of them forgets first too, so none is found signed in with them.
pub(crate) fn forget_pending_agent_secrets() {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let pending: Vec<AccountRef> = core().with_untracked(|s| {
        if s.demo_mode {
            return Vec::new();
        }
        s.preferences
            .agent_modules
            .pending_forgets
            .iter()
            .filter_map(|id| account_ref(id))
            .filter(|a| host.provides(a.provider().as_str()))
            .collect()
    });
    forget_in_background(&host, pending);
}

/// Asks `host` to have each of `providers`' modules delete what it keeps for it, each on a worker
/// thread.
fn forget_in_background(host: &Arc<ModuleHost>, providers: Vec<AccountRef>) {
    for provider in providers {
        let host = Arc::clone(host);
        let revision = ProviderRevision::capture(&host, provider.provider());
        let id = provider.clone();
        run_in_background(
            format!("{}: forgetting what its module keeps", id.id()),
            move || host.forget_secrets(id.id()),
            move |result| {
                if revision.current() {
                    settle_pending_forget(&provider, host_answer(result));
                }
            },
        );
    }
}

/// Whether `provider`'s module is still to delete the secrets it keeps for it, as
/// [`forget_agent_secrets`] left it to do once it loads. Never in Demo Mode.
fn forget_pending(provider: &AccountRef) -> bool {
    core().with_untracked(|s| {
        !s.demo_mode
            && s.preferences
                .agent_modules
                .pending_forgets
                .contains(provider.id())
    })
}

/// Keeps what came of asking `provider`'s module to delete the secrets it keeps for it: done, its
/// forget no longer waits; no module that is on provides it now, or the host has shut down, so it
/// waits for its module to load; any other error is shown on Preferences.
fn settle_pending_forget(provider: &AccountRef, forgot: Result<(), HostError>) {
    let agent = provider.provider().as_str();
    match forgot {
        Ok(()) => {
            log::info!(target: "bruk::modules", "agent.secrets_forgotten agent={agent}");
            set_forget_pending(std::slice::from_ref(provider), false);
        }
        Err(
            err @ (HostError::UnknownAgent(_) | HostError::ModuleOff { .. } | HostError::ShutDown),
        ) => {
            log::info!(
                target: "bruk::modules",
                "agent.secrets_forget_pending agent={agent} reason={err}"
            );
            set_forget_pending(std::slice::from_ref(provider), true);
        }
        Err(err) => {
            log::warn!(
                target: "bruk::modules",
                "agent.forget_secrets_failed agent={agent} error={err}"
            );
            preferences_window().update(|prefs_window| {
                prefs_window.preferences_error = Some(format!(
                    "Couldn't delete the secrets Bruk keeps for {}: {err}",
                    provider.provider().label()
                ));
            });
        }
    }
}

/// Keeps whether each of `providers`' modules is still to delete what it keeps for it, and saves
/// Preferences when that changed.
fn set_forget_pending(providers: &[AccountRef], pending: bool) {
    let changes = core().with_untracked(|s| {
        providers.iter().any(|provider| {
            s.preferences
                .agent_modules
                .pending_forgets
                .contains(provider.id())
                != pending
        })
    });
    if !changes {
        return;
    }
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let waiting = &mut core.preferences.agent_modules.pending_forgets;
                    for provider in providers {
                        if pending {
                            waiting.insert(provider.id().to_owned());
                        } else {
                            waiting.remove(provider.id());
                        }
                    }
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Forgets the pages read so far (only `provider`'s, when given), so they're read again from their
/// modules the next time they're shown: when Preferences opens again. Pages with an install,
/// sign-in or action still running are kept.
pub(crate) fn forget_agent_module_pages(provider: Option<&AgentProviderId>) {
    let forgets = |slug: &str, page: &AgentModulePage| {
        let busy = page.checking_status
            || page.install.is_some()
            || page.sign_in.is_some()
            || page.signing_out
            || page.action_running.is_some();
        !busy && provider.is_none_or(|provider| Some(provider.as_str()) == slug.split(':').next())
    };
    let any =
        pages().with_untracked(|pages| pages.0.iter().any(|(id, page)| forgets(id.as_str(), page)));
    if any {
        pages().update(|pages| pages.0.retain(|id, page| !forgets(id.as_str(), page)));
    }
}

/// Stops the agents' installs and sign-ins still going, for a reset, which deletes what they're
/// for. Call it on the UI thread.
pub(crate) fn cancel_installs_and_sign_ins() {
    for install in installs()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
    {
        install.cancel();
    }
    if let Some(host) = module_host_slot().current() {
        for agent in host.agents() {
            for account in accounts_for(&agent.descriptor.id) {
                host.cancel_sign_in(account.id());
            }
        }
    }
}

/// Forgets every agent's page and what the modules said of their agents, for a reset.
pub(crate) fn forget_everything() {
    pages().set(AgentPages::default());
    global::<ModuleAgents>().set(ModuleAgents::default());
}

/// The modules this Bruk's module host loads instead of Bruk's built-in ones, for headless UI
/// tests ([`replace_builtin_modules`]). Each Bruk open in the process keeps its own, so tests that
/// open several side by side each load their own.
#[derive(Clone, Default)]
struct ReplacedModules(Option<Vec<Arc<dyn Module>>>);

/// Makes this Bruk's module host load `modules` instead of Bruk's built-in modules, from the next
/// time it starts (when the store is initialised). For headless UI tests, which mustn't reach the
/// ACP Registry. Call it on the UI thread before the store is initialised (a UI set's setup,
/// `Registry::setup`, runs there before the app's root): other Bruks in the process (tests open
/// several) keep loading their own modules.
pub fn replace_builtin_modules(modules: Vec<Arc<dyn Module>>) {
    global::<ReplacedModules>().set(ReplacedModules(Some(modules)));
}

/// The modules a test put in place of Bruk's built-in ones in this Bruk, if any. Outside the UI
/// (a unit test of the state), none.
pub(crate) fn replaced_modules() -> Option<Vec<Arc<dyn Module>>> {
    try_global::<ReplacedModules>().and_then(|replaced| replaced.with_untracked(|r| r.0.clone()))
}

/// The agents Bruk's built-in modules provide, read once.
static BUILTIN_AGENTS: OnceLock<Vec<AgentProviderId>> = OnceLock::new();

/// The agents Bruk's built-in modules provide, in load order, then any other agent of the modules
/// the host loads instead (a test's), leaving out those whose module is turned off: what Settings ›
/// Providers offers to add, and what a project can default to. Read from the modules' manifests,
/// so they're known before the host has started, whichever module provides them; which modules are
/// turned off is known once it has ([`agent_turned_off`]).
pub fn offered_agents() -> Vec<AgentProviderId> {
    let mut agents = manifest_agents();
    module_agents(|modules| {
        agents.retain(|agent| !modules.turned_off.contains_key(agent));
        // External providers enter the picker only after their handlers are registered.
        for agent in &modules.provided {
            if !agents.contains(agent) {
                agents.push(agent.clone());
            }
        }
    });
    agents
}

/// The agents the modules' manifests list, whether their module is on or off: see
/// [`offered_agents`].
fn manifest_agents() -> Vec<AgentProviderId> {
    let mut agents = BUILTIN_AGENTS
        .get_or_init(|| agents_provided_by(&factory_modules::builtin_modules()))
        .clone();
    for agent in replaced_modules()
        .as_deref()
        .map(agents_provided_by)
        .unwrap_or_default()
    {
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    agents
}

/// The agents `modules` list in their manifests, each once, in order.
fn agents_provided_by(modules: &[Arc<dyn Module>]) -> Vec<AgentProviderId> {
    let mut agents: Vec<AgentProviderId> = Vec::new();
    for module in modules {
        for agent in module.manifest().contributions.agent_providers {
            if !agents.contains(&agent) {
                agents.push(agent);
            }
        }
    }
    agents
}

/// What the module host that is up says of the agents' modules: nothing until it has started.
/// Settings › Providers and Project Settings leave out the agents whose module is turned off (an
/// added one comes back as it was when its module is turned on again), and a chat whose agent no
/// module that is on provides is frozen (BRUK-104).
#[derive(Clone, Default, PartialEq)]
struct ModuleAgents {
    /// Read from a host that had started.
    known: bool,
    /// The agents a module that is turned off lists, and no module that is on provides, with that
    /// module's name.
    turned_off: BTreeMap<AgentProviderId, String>,
    /// The agents the modules that are on provide.
    provided: BTreeSet<AgentProviderId>,
}

/// Reads what the module host says of the agents' modules, as the UI follows it. Outside the UI
/// (a unit test), nothing is known.
fn module_agents<T>(read: impl FnOnce(&ModuleAgents) -> T) -> Option<T> {
    try_global::<ModuleAgents>().map(|agents| agents.with(read))
}

/// Whether `provider`'s module is turned off in Settings › Modules, so Settings › Providers
/// and Project Settings leave the agent out. Known once the module host has started.
pub fn agent_turned_off(provider: &AgentProviderId) -> bool {
    module_agents(|agents| agents.turned_off.contains_key(provider)).unwrap_or(false)
}

/// Keep a saved account for later, but never select a missing or disabled
/// provider for new work. Built-in metadata is available during startup.
pub fn agent_selectable(provider: &AgentProviderId) -> bool {
    match agent_module_reach(provider) {
        AgentModuleReach::Provided => true,
        AgentModuleReach::Unknown => manifest_agents().contains(provider),
        AgentModuleReach::Missing | AgentModuleReach::TurnedOff(_) => false,
    }
}

/// Whether a module can run an agent, as the module host that is up says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AgentModuleReach {
    /// The host hasn't started: work waits for it.
    Unknown,
    /// A module that is on provides the agent.
    Provided,
    /// The agent runs through the module named, which is turned off in Settings › Modules.
    TurnedOff(String),
    /// No module the host loaded provides the agent.
    Missing,
}

/// Whether a module can run `provider`, following modules being turned on and off.
pub(crate) fn agent_module_reach(provider: &AgentProviderId) -> AgentModuleReach {
    module_agents(|agents| {
        if !agents.known {
            AgentModuleReach::Unknown
        } else if agents.provided.contains(provider) {
            AgentModuleReach::Provided
        } else if let Some(module) = agents.turned_off.get(provider) {
            AgentModuleReach::TurnedOff(module.clone())
        } else {
            AgentModuleReach::Missing
        }
    })
    .unwrap_or(AgentModuleReach::Unknown)
}

/// What `host` says of the agents' modules: the agents the modules that are on provide, and
/// those the modules that are turned off list but no module that is on provides.
fn module_agents_in(host: &ModuleHost) -> ModuleAgents {
    let turned_off = host
        .module_infos()
        .into_iter()
        .filter(|module| !module.enabled)
        .flat_map(|module| {
            let name = module.manifest.name;
            module
                .manifest
                .contributions
                .agent_providers
                .into_iter()
                .map(move |agent| (agent, name.clone()))
        })
        .filter(|(agent, _)| !host.provides(agent.as_str()))
        .collect();
    let provided = host
        .agents()
        .into_iter()
        .map(|agent| agent.descriptor.id)
        .collect();
    ModuleAgents {
        known: true,
        turned_off,
        provided,
    }
}

/// Reads what the host that is up says of the agents' modules, after it started or a module was
/// turned on or off, and the names they give their agents: a module turned on names its agents
/// only then. Views that follow both draw again once.
pub(crate) fn refresh_module_agents() {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let read = module_agents_in(&host);
    remember_agent_names(&host);
    batch(|| {
        let agents = global::<ModuleAgents>();
        if agents.with_untracked(|agents| *agents != read) {
            agents.update(|agents| *agents = read);
        }
        agent_names_changed();
        publish(AppEvent::AgentsNamed);
    });
}

/// Has a unit test's modules, as if their host had started, provide `provided`, with each agent of
/// `turned_off` listed by the turned-off module named.
#[cfg(test)]
pub(crate) fn set_module_agents(
    provided: &[AgentProviderId],
    turned_off: &[(AgentProviderId, &str)],
) {
    global::<ModuleAgents>().set(ModuleAgents {
        known: true,
        turned_off: turned_off
            .iter()
            .map(|(agent, module)| (agent.clone(), (*module).to_owned()))
            .collect(),
        provided: provided.iter().cloned().collect(),
    });
}

/// What the window does once the module host has started: it says so to this Bruk's subscribers
/// ([`AppEvent::ModuleHostStarted`]), has the modules forget what Reset Settings left them to,
/// and reads what the host says of the agents' modules and their names. On the UI thread.
pub(crate) fn modules_started() {
    publish(AppEvent::ModuleHostStarted);
    // What Reset Settings left for the modules to forget goes as they load.
    forget_pending_agent_secrets();
    refresh_module_agents();
}

/// The version of the names modules give their agents ([`factory_types::agent_names_version`])
/// this Bruk's views last drew: from when a view first read a name, and moved on once modules name
/// their agents ([`agent_names_changed`]). The names themselves aren't a signal, so a view that
/// shows an agent's name or badge reads it through [`agent_label`] or [`agent_badge`], which follow
/// this, and draws it again once the agent's module names it (BRUK-251). Views drawn before the
/// module host has started otherwise kept the name Bruk takes from the agent's id.
#[derive(Clone, Copy, PartialEq)]
struct AgentNamesVersion(u64);

impl Default for AgentNamesVersion {
    fn default() -> Self {
        Self(factory_types::agent_names_version())
    }
}

/// The agent's name, as its module gives it ([`ProviderLabel::label`]). Read in a reactive
/// closure, such as a `text`'s, a `computed` or a `dynamic`, it draws that again once the module
/// names the agent, which it may do only after the view first showed.
pub fn agent_label(provider: &AgentProviderId) -> String {
    follow_agent_names();
    provider.label()
}

/// The agent's badge, as its module gives it ([`ProviderLabel::badge`]), followed as
/// [`agent_label`] follows its name.
pub fn agent_badge(provider: &AgentProviderId) -> String {
    follow_agent_names();
    provider.badge()
}

/// Has the reactive closure reading an agent's names run again once modules name their agents:
/// before it reads them, so a module naming an agent in between still does. Outside the UI (a
/// unit test, or a worker thread), nothing follows them.
fn follow_agent_names() {
    if let Some(version) = try_global::<AgentNamesVersion>() {
        version.with(|_| ());
    }
}

/// Draws the agents' names and badges again where views show them, if modules have named their
/// agents, or named them otherwise, since the views last read them. On the UI thread.
fn agent_names_changed() {
    let now = factory_types::agent_names_version();
    let version = global::<AgentNamesVersion>();
    if version.with_untracked(|version| version.0 != now) {
        version.set(AgentNamesVersion(now));
    }
}

/// Keeps the name and badge each agent's module gives it, so Bruk shows them everywhere it names
/// the agent ([`ProviderLabel`], [`agent_label`]): the agents of the modules `host` loaded.
pub(crate) fn remember_agent_names(host: &ModuleHost) {
    for agent in host.agents() {
        remember_names_of(&agent.descriptor);
    }
}

/// Keeps the names of Bruk's built-in agents before the module host has loaded them, so they show
/// from the first frame.
pub(crate) fn remember_builtin_agent_names() {
    for descriptor in factory_modules::builtin_agent_descriptors() {
        remember_names_of(&descriptor);
    }
}

fn remember_names_of(descriptor: &AgentDescriptor) {
    factory_types::remember_agent_names(&descriptor.id, &descriptor.name, &descriptor.short_badge);
}

/// The modules this Bruk's host loads: Bruk's built-in ones unless a test replaced them
/// ([`replace_builtin_modules`]). Call it on the UI thread.
pub(crate) fn modules_to_load() -> Vec<Arc<dyn Module>> {
    replaced_modules().unwrap_or_else(factory_modules::builtin_modules)
}

#[cfg(test)]
mod tests {
    use nsh_core::element::Runtime;

    use super::*;

    /// Each check that lands says so to the Bruk's subscribers, with what it found, whether it
    /// changed the agent's last check or not (BRUK-255).
    #[test]
    fn an_agent_check_landed_says_what_it_found() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let state = crate::tests::state_for(&temp.path().join("factory.db"));
        crate::state::update_app_state(|s| s.set(state));
        let feed = crate::app_events().feed();
        let claude = AgentProviderId::from_static("claude");
        let ready = AgentModuleCheck::Ready {
            version: "2.1.0".to_owned(),
            account: Some("me@example.com".to_owned()),
            plan: None,
        };
        let account = AccountRef::new(&claude, "claude").unwrap();
        core().update(|s| {
            s.preferences.add_agent_account(&claude);
        });
        record_check(&account, ready.clone(), Offered::default(), false);
        // The same again changes nothing, and still landed.
        record_check(&account, ready.clone(), Offered::default(), false);
        let landed = AppEvent::AgentCheckLanded {
            agent: claude.clone(),
            status: ready.clone(),
        };
        // The first was saved, as it changed the agent's last check.
        assert_eq!(
            feed.heard(),
            [AppEvent::SettingsSaved, landed.clone(), landed]
        );
        assert_eq!(
            core().with_untracked(|core| core
                .preferences
                .agent_modules
                .last_check("claude")
                .cloned()),
            Some(ready)
        );
    }

    #[test]
    fn checks_catalogs_and_refusals_follow_the_account_across_removal_and_restart() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let db = temp.path().join("factory.db");
        let mut state = crate::tests::state_for(&db);
        let provider = AgentProviderId::from_static("pilot");
        let work = state
            .core
            .preferences
            .add_named_agent_account(&provider, "Work")
            .unwrap();
        let home = state
            .core
            .preferences
            .add_named_agent_account(&provider, "Home")
            .unwrap();
        crate::state::update_app_state(|s| s.set(state));
        let work = AccountRef::new(&provider, &work).unwrap();
        let home = AccountRef::new(&provider, &home).unwrap();
        let check = |account: &AccountRef, model: &str, ownership| {
            record_check(
                account,
                AgentModuleCheck::Ready {
                    version: "1".to_owned(),
                    account: None,
                    plan: None,
                },
                Offered {
                    ownership,
                    models: Some(model_options(&[SelectChoice::new(model, model)])),
                    efforts: Some(vec![SelectChoice::new(model, model)]),
                    unverified: None,
                },
                false,
            );
        };
        check(&home, "small", LoginOwnership::Linked);
        check(&work, "large", LoginOwnership::Managed);
        core().update(|s| {
            s.note_found_signed_out(home.id());
            assert!(s.sign_out_found(home.id()));
            assert!(!s.sign_out_found(work.id()));
            assert_eq!(
                s.preferences
                    .agent_account(home.id())
                    .unwrap()
                    .login_ownership,
                LoginOwnership::Linked
            );
            assert_eq!(
                s.preferences
                    .agent_account(home.id())
                    .unwrap()
                    .available_models[0]
                    .value,
                "small"
            );
            s.preferences.remove_agent_account_by_id(home.id()).unwrap();
        });
        check(&home, "late", LoginOwnership::Managed);
        check(&work, "new", LoginOwnership::Managed);
        let loaded = crate::tests::state_for(&db);
        let prefs = &loaded.core.preferences;
        assert!(prefs.agent_account(home.id()).is_none());
        assert!(prefs.agent_modules.last_check(home.id()).is_none());
        let account = prefs.agent_account_for(&provider).unwrap();
        assert_eq!(account.login_ownership, LoginOwnership::Managed);
        assert_eq!(account.available_models[0].value, "new");
        assert_eq!(account.available_efforts[0].value, "new");
    }

    #[test]
    fn the_agents_on_offer_come_from_the_modules_manifests() {
        let offered: Vec<String> = offered_agents()
            .into_iter()
            .map(AgentProviderId::into_string)
            .collect();
        assert_eq!(offered, ["claude", "codex", "antigravity"]);
        // Each agent once, however many modules list it.
        let twice = [
            factory_modules::builtin_modules(),
            factory_modules::builtin_modules(),
        ]
        .concat();
        assert_eq!(agents_provided_by(&twice).len(), 3);
    }

    #[test]
    fn picker_follows_live_providers_outside_the_builtin_manifests() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let external = AgentProviderId::from_static("acme.remote");
        let claude = AgentProviderId::from_static("claude");
        set_module_agents(&[external.clone(), claude.clone()], &[]);
        let offered = offered_agents();
        assert!(offered.contains(&external));
        assert_eq!(offered.iter().filter(|id| **id == claude).count(), 1);
        set_module_agents(&[], &[(external.clone(), "Acme")]);
        assert!(!offered_agents().contains(&external));
        set_module_agents(&[], &[]);
        assert!(!offered_agents().contains(&external));
    }

    #[test]
    fn an_agent_is_turned_off_with_its_module() {
        /// A module that lists an agent in its manifest, or none.
        struct Listing(&'static str, Option<&'static str>);

        impl Module for Listing {
            fn manifest(&self) -> factory_module_api::ModuleManifest {
                let manifest = factory_module_api::ModuleManifest::new(
                    factory_module_api::ModuleId::from_static(self.0),
                    self.0,
                    "1.0.0",
                );
                match self.1 {
                    Some(agent) => {
                        manifest.with_agent_provider(AgentProviderId::from_static(agent))
                    }
                    None => manifest,
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(factory_modules::MemorySettings::new());
        factory_modules::SettingsBackend::set_module_enabled(
            settings.as_ref(),
            &factory_module_api::ModuleId::from_static("acme.off"),
            false,
        )
        .unwrap();
        let host = ModuleHost::start(
            factory_modules::ModuleHostConfig::new(dir.path().join("modules"))
                .with_settings(settings),
            vec![
                Arc::new(Listing("acme.off", Some("claude"))),
                Arc::new(Listing("acme.idle", None)),
            ],
        );
        // Codex isn't listed by any module the host loaded, so it isn't turned off either, and
        // no module that is on provides an agent.
        let agents = module_agents_in(&host);
        assert!(agents.known);
        assert_eq!(
            agents.turned_off,
            BTreeMap::from([(
                AgentProviderId::from_static("claude"),
                "acme.off".to_owned()
            )])
        );
        assert!(agents.provided.is_empty());
    }

    #[test]
    fn only_https_and_this_macs_http_sign_in_pages_open() {
        assert!(is_openable_sign_in_url(
            "https://claude.ai/oauth/authorize?x=1"
        ));
        assert!(is_openable_sign_in_url(
            "http://localhost:1455/auth/callback"
        ));
        assert!(is_openable_sign_in_url("http://127.0.0.1/cb"));
        assert!(is_openable_sign_in_url("http://[::1]:8080/cb"));
        assert!(!is_openable_sign_in_url("http://example.com/login"));
        assert!(!is_openable_sign_in_url(
            "http://localhost.example.com/login"
        ));
        assert!(!is_openable_sign_in_url("file:///etc/passwd"));
        assert!(!is_openable_sign_in_url("javascript:alert(1)"));
        assert!(!is_openable_sign_in_url("https://"));
    }

    #[test]
    fn a_host_call_whose_worker_panicked_fails_without_reading_as_cancelled_or_timed_out() {
        assert_eq!(host_answer(Ok(Ok(5))), Ok(5));
        let err = host_answer::<()>(Err(WorkerPanicked)).unwrap_err();
        assert_eq!(err.to_string(), "Bruk hit an unexpected error");
        assert!(!err.is_cancelled());
        assert!(!is_timeout(&err));
    }

    /// Whether something was sent on `changes` since it was last read, without waiting.
    fn woken(changes: &ThreadChannelRx<()>) -> bool {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        matches!(
            pin!(changes.next_batch()).poll(&mut cx),
            Poll::Ready(Some(_))
        )
    }

    /// An install's follow is woken by each report of its progress, to show it then, rather than
    /// reading it again every so often.
    #[test]
    fn each_report_of_an_installs_progress_wakes_its_follow() {
        let (followed, changes) = Followed::<()>::new("a test's follow");
        assert!(!woken(&changes));
        let report = ProgressReport::bytes("Downloading Claude 1.2.0", 10, Some(100));
        FollowedProgress(Arc::clone(&followed)).report(report.clone());
        assert!(woken(&changes));
        assert_eq!(followed.progress(), Some(report));
        assert!(!woken(&changes), "a report wakes it once");
    }

    /// A page a sign-in asks to have opened wakes the sign-ins being followed at once, so it opens
    /// on the UI thread right away, and a sign-in no longer followed is let go.
    #[test]
    fn a_page_a_sign_in_asks_to_open_wakes_the_sign_ins_followed() {
        const LOGIN: &str = "https://claude.ai/oauth/authorize?from=wake-test";
        let pages = Arc::new(SignInPages::default());
        let (followed, changes) = Followed::<()>::new("a test's follow");
        pages.follow(&followed.changed);
        opening_in(Arc::clone(&pages)).open(LOGIN).unwrap();
        assert!(woken(&changes));
        assert_eq!(pages.take_waiting(), [LOGIN]);

        // Followed no longer, it's let go once the next sign-in is followed.
        drop(changes);
        let (next, next_changes) = Followed::<()>::new("a test's follow");
        pages.follow(&next.changed);
        assert!(
            !pages
                .followed
                .lock()
                .unwrap()
                .iter()
                .any(ThreadChannelTx::is_closed)
        );
        opening_in(Arc::clone(&pages)).open(LOGIN).unwrap();
        assert!(woken(&next_changes));
        assert_eq!(pages.take_waiting(), [LOGIN]);
    }

    /// A page one Bruk's sign-in asks to have opened waits for that Bruk's UI thread and wakes its
    /// sign-ins alone: another Bruk open beside it in the process (tests open several) neither
    /// opens it nor is woken.
    #[test]
    fn a_page_opens_in_the_bruk_whose_sign_in_asked_for_it() {
        const LOGIN: &str = "https://claude.ai/oauth/authorize?from=two-bruks";
        let (ours, theirs) = (Runtime::default(), Runtime::default());
        let (our_sign_in, our_changes) = Followed::<()>::new("a test's follow");
        let (their_sign_in, their_changes) = Followed::<()>::new("a test's follow");
        let opener = {
            let _entered = ours.enter();
            open_pages_for(&our_sign_in.changed);
            browser_opener()
        };
        {
            let _entered = theirs.enter();
            open_pages_for(&their_sign_in.changed);
        }

        // The module host opens it from a thread of its own.
        std::thread::spawn(move || opener.open(LOGIN))
            .join()
            .unwrap()
            .unwrap();
        assert!(woken(&our_changes));
        assert!(!woken(&their_changes));
        {
            let _entered = theirs.enter();
            assert!(sign_in_pages().take_waiting().is_empty());
        }
        let _entered = ours.enter();
        assert_eq!(sign_in_pages().take_waiting(), [LOGIN]);
    }

    /// Stop reaches the install running in the Bruk it's pressed in, and leaves an install of the
    /// same agent in another Bruk beside it going.
    #[test]
    fn stop_reaches_only_the_install_of_the_bruk_it_is_pressed_in() {
        let claude = AgentProviderId::from_static("claude");
        let (ours, theirs) = (Runtime::default(), Runtime::default());
        let running = CancelToken::new();
        {
            let _entered = theirs.enter();
            installs()
                .lock()
                .unwrap()
                .insert(claude.as_str().to_owned(), running.clone());
        }
        {
            let _entered = ours.enter();
            cancel_agent_module_install(&AccountRef::new(&claude, "claude").unwrap());
        }
        assert!(!running.is_cancelled());
        let _entered = theirs.enter();
        cancel_agent_module_install(&AccountRef::new(&claude, "claude").unwrap());
        assert!(running.is_cancelled());
    }

    /// Each Bruk open in the process loads the modules a test put in place of Bruk's built-in ones
    /// in it, and offers their agents, while another Bruk beside it loads Bruk's own.
    #[test]
    fn each_bruk_loads_the_modules_put_in_its_place() {
        struct Acme;

        impl Module for Acme {
            fn manifest(&self) -> factory_module_api::ModuleManifest {
                factory_module_api::ModuleManifest::new(
                    factory_module_api::ModuleId::from_static("acme.agent"),
                    "Acme",
                    "1.0.0",
                )
                .with_agent_provider(AgentProviderId::from_static("acme"))
            }
        }

        let ids = |modules: Vec<Arc<dyn Module>>| -> Vec<String> {
            modules
                .iter()
                .map(|module| module.manifest().id.as_str().to_owned())
                .collect()
        };
        let acme = AgentProviderId::from_static("acme");
        let (replaced, builtin) = (Runtime::default(), Runtime::default());
        {
            let _entered = replaced.enter();
            replace_builtin_modules(vec![Arc::new(Acme)]);
        }
        {
            let _entered = builtin.enter();
            assert_eq!(
                ids(modules_to_load()),
                ids(factory_modules::builtin_modules())
            );
            assert!(!offered_agents().contains(&acme));
        }
        let _entered = replaced.enter();
        assert_eq!(ids(modules_to_load()), ["acme.agent"]);
        assert!(offered_agents().contains(&acme));
    }
}
