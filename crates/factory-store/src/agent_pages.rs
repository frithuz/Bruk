//! Agent settings pages drawn from what each agent module reports (BRUK-67).
//!
//! When an agent's "Use the new agent module" switch is on, Preferences › Providers shows a page
//! built from the module, through the module host: who the agent is and its caveats
//! ([`AgentDescriptor`]), whether it is installed and signed in ([`AgentStatus`]), and its
//! settings ([`SettingsSchema`]). Bruk draws all of it itself; nothing here knows which agent it
//! is showing.
//!
//! Every call into the host blocks, so each runs on a worker thread and its answer is applied on
//! the UI thread. Installs and sign-ins are followed while they run: their progress, the page to
//! sign in at and the device code are read every quarter second. Pages are kept in a signal of
//! their own, so following an install doesn't draw the rest of the app again.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use factory_module_api::{
    CancelToken, Module, ModuleError, ProgressReport, ProgressSink,
    agent::{
        AgentDescriptor, AgentError, AgentStatus, AuthEvent, AuthMethodKind, AuthStatus,
        InstallRequest, InstallStatus, SignInRequest,
    },
    secret::SecretString,
    services::SettingsScope,
    settings::{FieldProblem, SettingActionOutcome, SettingsMap, SettingsSchema},
};
use factory_modules::{BrowserOpener, HostError, ModuleHost, SignInProgress};
use factory_types::ProviderKind;
use nsh_core::prelude::*;
use serde_json::Value;

use crate::{module_host, spawn_blocking_task};

/// How often a running install or sign-in is read again.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

/// How long a page waits for the module host to start before saying it hasn't.
const HOST_START_WAIT: Duration = Duration::from_secs(20);
const HOST_START_POLL: Duration = Duration::from_millis(250);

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
    status_generation: u64,
    host_waited: Duration,
}

impl AgentModulePage {
    /// The agent's name, or the provider's when the module hasn't said yet.
    pub fn name(&self, provider: ProviderKind) -> String {
        self.descriptor
            .as_ref()
            .map_or_else(|| provider.label().to_owned(), |d| d.name.clone())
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
struct AgentPages(BTreeMap<&'static str, AgentModulePage>);

fn pages() -> Signal<AgentPages> {
    global::<AgentPages>()
}

/// `provider`'s page as it stands (empty until [`ensure_agent_module_page`] has read it).
pub fn agent_module_page(provider: ProviderKind) -> AgentModulePage {
    pages().with(|pages| pages.0.get(provider.slug()).cloned().unwrap_or_default())
}

fn page_untracked(provider: ProviderKind) -> AgentModulePage {
    pages().with_untracked(|pages| pages.0.get(provider.slug()).cloned().unwrap_or_default())
}

/// Changes `provider`'s page, and draws it again only when something changed.
fn update_page(provider: ProviderKind, f: impl FnOnce(&mut AgentModulePage)) {
    let mut page = page_untracked(provider);
    let before = page.clone();
    f(&mut page);
    if page != before {
        pages().update(|pages| {
            pages.0.insert(provider.slug(), page);
        });
    }
}

/// Runs `work` on a worker thread and `done` with its answer on the UI thread.
fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) {
    Owner::detached().run(|| {
        spawn(async move {
            done(spawn_blocking_task(work).await);
        });
    });
}

/// The host and the agent's id, or why the page can't be shown.
fn host_for(provider: ProviderKind) -> Result<Arc<ModuleHost>, Unavailable> {
    let label = provider.label();
    let Some(host) = module_host() else {
        return Err(Unavailable::Starting(format!(
            "Bruk's module host is starting. {label}'s page shows once it has loaded."
        )));
    };
    if !host.provides(provider.slug()) {
        let why = host
            .failures()
            .first()
            .map(|failure| format!(" A module didn't load: {}.", failure.error))
            .unwrap_or_default();
        return Err(Unavailable::Missing(format!(
            "No agent module for {label} is loaded.{why} Turn \u{201c}Use the new agent module\u{201d} off to use the {label} CLI."
        )));
    }
    Ok(host)
}

enum Unavailable {
    Starting(String),
    Missing(String),
}

/// Reads `provider`'s page from its module unless it has been read (or is being read) already.
/// Called when the page is shown.
pub fn ensure_agent_module_page(provider: ProviderKind) {
    let page = page_untracked(provider);
    if page.loading || page.descriptor.is_some() {
        return;
    }
    load_agent_module_page(provider);
}

/// Reads `provider`'s page from its module again: who it is, its settings and its status.
pub fn load_agent_module_page(provider: ProviderKind) {
    let host = match host_for(provider) {
        Ok(host) => host,
        Err(Unavailable::Starting(reason)) => {
            let waited = page_untracked(provider).host_waited;
            if waited >= HOST_START_WAIT {
                update_page(provider, |page| {
                    page.loading = false;
                    page.unavailable = Some(
                        "Bruk's module host didn't start. Quit and reopen Bruk, or turn \u{201c}Use the new agent module\u{201d} off."
                            .to_owned(),
                    );
                });
                return;
            }
            update_page(provider, |page| {
                page.loading = true;
                page.unavailable = Some(reason);
                page.host_waited = waited + HOST_START_POLL;
            });
            Owner::detached().run(|| {
                set_timeout(HOST_START_POLL, move || load_agent_module_page(provider));
            });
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
        page.host_waited = Duration::ZERO;
    });
    let slug = provider.slug();
    in_background(
        move || {
            let descriptor = host.agent(slug).map(|info| info.descriptor);
            let schema = host.settings_schema(slug);
            let values = host.settings(slug, SettingsScope::Global);
            (descriptor, schema, values)
        },
        move |(descriptor, schema, values)| {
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
            refresh_agent_module_status(provider);
        },
    );
}

/// Asks the module again whether the agent is installed and signed in.
pub fn refresh_agent_module_status(provider: ProviderKind) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    let mut generation = 0;
    update_page(provider, |page| {
        page.status_generation += 1;
        generation = page.status_generation;
        page.checking_status = true;
    });
    let slug = provider.slug();
    in_background(
        move || host.status(slug),
        move |status| {
            update_page(provider, |page| {
                if page.status_generation != generation {
                    return;
                }
                page.checking_status = false;
                match status {
                    Ok(status) => page.status = Some(status),
                    Err(err) => {
                        page.error = Some(format!("Bruk couldn't check the agent's status: {err}"))
                    }
                }
            });
        },
    );
}

fn reload_schema(provider: ProviderKind) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    let slug = provider.slug();
    in_background(
        move || {
            (
                host.settings_schema(slug),
                host.settings(slug, SettingsScope::Global),
            )
        },
        move |(schema, values)| {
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

/// The newest values waiting to be saved, per agent, so saves that overtake each other still
/// leave the newest values stored.
static PENDING_SAVES: Mutex<BTreeMap<&'static str, SettingsMap>> = Mutex::new(BTreeMap::new());
static SAVING: Mutex<()> = Mutex::new(());

/// Sets one field on `provider`'s page, or clears it back to its default with `None`, and saves
/// the page. A value that doesn't fit its field isn't saved; the page lists the problem instead.
pub fn set_agent_module_setting(provider: ProviderKind, field_id: &str, value: Option<Value>) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    let page = page_untracked(provider);
    let Some(schema) = page.schema.as_ref() else {
        return;
    };
    if schema.field(field_id).is_none() {
        return;
    }
    let mut values = page.values.clone();
    match value {
        Some(value) => values.insert(field_id.to_owned(), value),
        None => values.remove(field_id),
    };
    let problems: Vec<FieldProblem> = schema
        .check_values(&values)
        .into_iter()
        .filter(|problem| problem.field == field_id)
        .collect();
    if !problems.is_empty() {
        update_page(provider, |page| {
            page.problems.retain(|problem| problem.field != field_id);
            page.problems.extend(problems);
        });
        return;
    }
    update_page(provider, |page| {
        page.problems.retain(|problem| problem.field != field_id);
        page.values = values.clone();
        page.error = None;
    });
    let slug = provider.slug();
    PENDING_SAVES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(slug, values);
    in_background(
        move || {
            let _saving = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
            let newest = PENDING_SAVES
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(slug);
            newest.map_or(Ok(()), |values| {
                host.save_settings(slug, SettingsScope::Global, &values)
            })
        },
        move |saved| {
            update_page(provider, |page| match saved {
                Ok(()) => {}
                Err(HostError::InvalidSettings(problems)) => page.problems = problems,
                Err(err) => page.error = Some(format!("Bruk couldn't save the settings: {err}")),
            });
        },
    );
}

/// Runs one of the page's action buttons, with the values on the page.
pub fn run_agent_module_action(provider: ProviderKind, action_id: &str) {
    let Ok(host) = host_for(provider) else {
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
    let slug = provider.slug();
    in_background(
        move || host.invoke_setting_action(slug, &action_id, &values),
        move |outcome| {
            update_page(provider, |page| {
                page.action_running = None;
                if let Err(err) = &outcome {
                    page.error = Some(err.to_string());
                }
            });
            match outcome {
                Ok(SettingActionOutcome::RefreshSchema) => reload_schema(provider),
                Ok(SettingActionOutcome::RefreshStatus) => refresh_agent_module_status(provider),
                _ => {}
            }
        },
    );
}

/// What a long call on a worker thread has reported, read from the UI thread while it runs.
struct Followed<T> {
    progress: Mutex<Option<ProgressReport>>,
    result: Mutex<Option<T>>,
}

impl<T> Followed<T> {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            progress: Mutex::new(None),
            result: Mutex::new(None),
        })
    }

    fn take_result(&self) -> Option<T> {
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
    }
}

/// Runs `work` on a worker thread, calls `tick` on the UI thread every [`FOLLOW_EVERY`] while
/// it runs, and `done` with its answer.
fn follow<T: Send + 'static>(
    followed: Arc<Followed<T>>,
    work: impl FnOnce() -> T + Send + 'static,
    tick: impl Fn(&Followed<T>) + 'static,
    done: impl FnOnce(T) + 'static,
) {
    let worker = followed.clone();
    let spawned = std::thread::Builder::new()
        .name("bruk-agent-page".to_owned())
        .spawn(move || {
            let result = work();
            *worker.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        });
    if let Err(err) = spawned {
        log::warn!(target: "bruk::modules", "agent_page.worker_failed error={err}");
        return;
    }
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                timer(FOLLOW_EVERY).await;
                tick(&followed);
                if let Some(result) = followed.take_result() {
                    done(result);
                    return;
                }
            }
        });
    });
}

/// The install, update or update check running for each agent, to cancel it.
static INSTALLS: Mutex<BTreeMap<&'static str, CancelToken>> = Mutex::new(BTreeMap::new());

/// Installs or updates the agent, or checks for an update, following its progress.
pub fn install_agent_module(provider: ProviderKind, request: InstallRequest) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    if page_untracked(provider).install.is_some() {
        return;
    }
    let checking = matches!(request, InstallRequest::CheckForUpdate);
    update_page(provider, |page| {
        page.install = Some(InstallActivity {
            checking,
            progress: None,
            stopping: false,
        });
        page.error = None;
        page.feedback = None;
    });
    let slug = provider.slug();
    let cancel = CancelToken::new();
    INSTALLS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(slug, cancel.clone());
    let followed = Followed::new();
    let sink = FollowedProgress(followed.clone());
    follow(
        followed,
        move || host.install_or_update(slug, request, &sink, &cancel),
        move |followed| {
            let progress = followed.progress();
            update_page(provider, |page| {
                if let Some(install) = page.install.as_mut() {
                    install.progress = progress;
                }
            });
        },
        move |result| {
            INSTALLS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(slug);
            update_page(provider, |page| {
                page.install = None;
                let name = page.name(provider);
                match result {
                    Ok(install) => {
                        page.feedback = Some(match (&install, checking) {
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
            refresh_agent_module_status(provider);
        },
    );
}

/// Stops the agent's install, update or update check.
pub fn cancel_agent_module_install(provider: ProviderKind) {
    let token = INSTALLS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(provider.slug())
        .cloned();
    if let Some(token) = token {
        token.cancel();
        update_page(provider, |page| {
            if let Some(install) = page.install.as_mut() {
                install.stopping = true;
            }
        });
    }
}

/// Keeps the agent at `version`, or lets it update again with `None`.
pub fn pin_agent_module_version(provider: ProviderKind, version: Option<String>) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    let slug = provider.slug();
    in_background(
        move || host.pin_version(slug, version),
        move |result| apply_install_change(provider, result),
    );
}

/// Goes back to the version installed before the last update.
pub fn rollback_agent_module_version(provider: ProviderKind) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    let slug = provider.slug();
    in_background(
        move || host.rollback_version(slug),
        move |result| {
            apply_install_change(provider, result);
            refresh_agent_module_status(provider);
        },
    );
}

fn apply_install_change(provider: ProviderKind, result: Result<InstallStatus, HostError>) {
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

/// Pages a sign-in asked to have opened, waiting for the UI thread to open them.
static PAGES_TO_OPEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// What the module host opens sign-in pages with: Bruk's UI, through the same call as every other
/// link Bruk opens. The host has already checked the URL and opens each page once.
pub(crate) fn browser_opener() -> Arc<dyn BrowserOpener> {
    Arc::new(|url: &str| -> Result<(), String> {
        PAGES_TO_OPEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(url.to_owned());
        Ok(())
    })
}

fn open_pages_waiting() {
    let urls = std::mem::take(&mut *PAGES_TO_OPEN.lock().unwrap_or_else(PoisonError::into_inner));
    for url in urls {
        // Whether it opened doesn't matter: the page shows the URL to open or copy.
        drop(nsh_core::element::open_url(url));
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
        drop(nsh_core::element::open_url(url.to_owned()));
    }
}

/// Signs in with one of the methods the agent offers. `secret` is what was typed for an API-key
/// method; it goes straight to the module and isn't kept.
pub fn sign_in_agent_module(provider: ProviderKind, method_id: &str, secret: Option<String>) {
    let Ok(host) = host_for(provider) else {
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
    let slug = provider.slug();
    let watcher = host.clone();
    let followed = Followed::new();
    follow(
        followed,
        move || host.sign_in(slug, request, &|_: AuthEvent| {}, &CancelToken::new()),
        move |_| {
            open_pages_waiting();
            let progress = watcher.sign_in_progress(slug);
            update_page(provider, |page| {
                if let (Some(activity), Some(progress)) = (page.sign_in.as_mut(), &progress) {
                    activity.update_from(progress);
                }
            });
        },
        move |result| {
            open_pages_waiting();
            let mut signed_in = false;
            update_page(provider, |page| {
                page.sign_in = None;
                let name = page.name(provider);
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
                refresh_agent_module_status(provider);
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
pub fn cancel_agent_module_sign_in(provider: ProviderKind) {
    let Ok(host) = host_for(provider) else {
        return;
    };
    if host.cancel_sign_in(provider.slug()) {
        update_page(provider, |page| {
            if let Some(activity) = page.sign_in.as_mut() {
                activity.stopping = true;
            }
        });
    }
}

/// Signs the agent out.
pub fn sign_out_agent_module(provider: ProviderKind) {
    let Ok(host) = host_for(provider) else {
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
    let slug = provider.slug();
    in_background(
        move || host.sign_out(slug),
        move |result| {
            update_page(provider, |page| {
                page.signing_out = false;
                let name = page.name(provider);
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
        },
    );
}

/// Forgets the pages read so far (only `provider`'s, when given), so they're read again from their
/// modules the next time they're shown: when Preferences opens again, or the switch is turned on
/// again. Pages with an install, sign-in or action still running are kept.
pub(crate) fn forget_agent_module_pages(provider: Option<ProviderKind>) {
    let forgets = |slug: &str, page: &AgentModulePage| {
        let busy = page.install.is_some()
            || page.sign_in.is_some()
            || page.signing_out
            || page.action_running.is_some();
        !busy && provider.is_none_or(|provider| provider.slug() == slug)
    };
    let any =
        pages().with_untracked(|pages| pages.0.iter().any(|(slug, page)| forgets(slug, page)));
    if any {
        pages().update(|pages| pages.0.retain(|slug, page| !forgets(slug, page)));
    }
}

/// The modules the host loads instead of Bruk's built-in ones, for headless UI tests.
static MODULES_OVERRIDE: Mutex<Option<Vec<Arc<dyn Module>>>> = Mutex::new(None);

/// Makes the module host load `modules` instead of Bruk's built-in modules, from the next time
/// it starts (when the store is initialised). For headless UI tests, which mustn't reach the ACP
/// Registry.
pub fn replace_builtin_modules(modules: Vec<Arc<dyn Module>>) {
    *MODULES_OVERRIDE
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(modules);
}

/// The modules the host loads: Bruk's built-in ones unless a test replaced them.
pub(crate) fn modules_to_load() -> Vec<Arc<dyn Module>> {
    MODULES_OVERRIDE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(factory_modules::builtin_modules)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
