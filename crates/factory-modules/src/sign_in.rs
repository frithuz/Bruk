//! Signing in through the host (BRUK-19).
//!
//! Every sign-in gets a timeout (the request's, or
//! [`SignInRequest::DEFAULT_TIMEOUT_SECS`]), a Cancel ([`ModuleHost::cancel_sign_in`]), and a
//! thread of its own. When Cancel is pressed, the timeout passes or Bruk quits, the module's
//! token fires, so it stops its login command or sends `$/cancel_request`; a module that hasn't
//! stopped a few seconds later is left behind, and the caller gets its answer anyway. So an
//! abandoned browser or device-code login can never keep an agent signing in until Bruk restarts.
//!
//! What the sign-in shows passes through the host on its way to the settings page: secrets are
//! removed, a page the agent wants opened is opened in the default browser by the
//! [`BrowserOpener`] (once per sign-in, `https` or this Mac's own `http` only), and everything
//! is kept for [`ModuleHost::sign_in_progress`], so a page opened later shows where the sign-in
//! is.
//!
//! [`ModuleHost::cancel_sign_in`]: crate::ModuleHost::cancel_sign_in
//! [`ModuleHost::sign_in_progress`]: crate::ModuleHost::sign_in_progress

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    AgentProviderId, CancelToken, ModuleError,
    agent::{AgentError, AuthEvent, AuthEventSink, AuthStatus, SignInRequest},
    services::diagnostic_id,
};

use crate::{
    HostError,
    clock::{SharedClock, Waker},
    host::{LoadedAgent, agent_reply, guard},
    lock,
    log::ActiveRedactors,
};

/// How long a module gets to stop after Cancel or the timeout before the host stops waiting.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(5);

/// How many of a sign-in's events [`SignInProgress`] keeps.
const KEPT_EVENTS: usize = 64;

/// Opens sign-in pages in the default browser. Bruk's UI sets one with
/// [`ModuleHost::set_browser_opener`](crate::ModuleHost::set_browser_opener); closures
/// `Fn(&str) -> Result<(), String>` are openers too.
pub trait BrowserOpener: Send + Sync {
    /// Opens `url`, or says why it couldn't.
    fn open(&self, url: &str) -> Result<(), String>;
}

impl<F> BrowserOpener for F
where
    F: Fn(&str) -> Result<(), String> + Send + Sync,
{
    fn open(&self, url: &str) -> Result<(), String> {
        self(url)
    }
}

/// A sign-in that is running, for the agent's settings page.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SignInProgress {
    pub method_id: String,
    /// What the sign-in has shown so far, oldest first (the last 64), with secrets removed, as
    /// the caller's sink got them.
    pub events: Vec<AuthEvent>,
    pub started: Instant,
    /// When it gives up.
    pub deadline: Instant,
    /// Cancel was pressed, the timeout passed or Bruk is quitting, and the sign-in is stopping.
    pub stopping: bool,
}

impl SignInProgress {
    /// The last page shown, and whether it's open already (the agent or Bruk opened it).
    pub fn url(&self) -> Option<(&str, bool)> {
        self.events.iter().rev().find_map(|event| match event {
            AuthEvent::OpenUrl {
                url,
                already_opened,
            } => Some((url.as_str(), *already_opened)),
            _ => None,
        })
    }

    /// The last device code shown, and where to enter it.
    pub fn device_code(&self) -> Option<(&str, &str)> {
        self.events.iter().rev().find_map(|event| match event {
            AuthEvent::DeviceCode {
                code,
                verification_url,
            } => Some((code.as_str(), verification_url.as_str())),
            _ => None,
        })
    }

    /// The last progress line.
    pub fn message(&self) -> Option<&str> {
        self.events.iter().rev().find_map(|event| match event {
            AuthEvent::Status { message } => Some(message.as_str()),
            _ => None,
        })
    }

    /// How long until it gives up.
    pub fn time_left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

struct Active {
    generation: u64,
    token: CancelToken,
    progress: SignInProgress,
}

/// The sign-ins running, one per agent at most.
pub(crate) struct SignIns {
    active: Mutex<BTreeMap<String, Active>>,
    generations: AtomicU64,
    opener: RwLock<Option<Arc<dyn BrowserOpener>>>,
    stop_grace: Duration,
    /// What the timeouts and the grace after them are read by: the system's clock, unless tests
    /// gave the host another.
    clock: SharedClock,
}

impl SignIns {
    pub(crate) fn new(stop_grace: Duration, clock: SharedClock) -> Self {
        Self {
            active: Mutex::default(),
            generations: AtomicU64::new(1),
            opener: RwLock::new(None),
            stop_grace,
            clock,
        }
    }

    pub(crate) fn set_opener(&self, opener: Option<Arc<dyn BrowserOpener>>) {
        *self
            .opener
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = opener;
    }

    fn opener(&self) -> Option<Arc<dyn BrowserOpener>> {
        self.opener
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn progress(&self, provider: &str) -> Option<SignInProgress> {
        lock(&self.active)
            .get(provider)
            .map(|active| active.progress.clone())
    }

    /// Cancels the agent's sign-in, if one runs. Says whether one did.
    pub(crate) fn cancel(&self, provider: &str) -> bool {
        let token = lock(&self.active).get_mut(provider).map(|active| {
            active.progress.stopping = true;
            active.token.clone()
        });
        token.is_some_and(|token| {
            token.cancel();
            true
        })
    }

    /// Cancels every sign-in (Bruk is quitting).
    pub(crate) fn cancel_all(&self) {
        let tokens: Vec<CancelToken> = lock(&self.active)
            .values_mut()
            .map(|active| {
                active.progress.stopping = true;
                active.token.clone()
            })
            .collect();
        for token in tokens {
            token.cancel();
        }
    }

    fn begin(
        &self,
        provider: &AgentProviderId,
        account: &str,
        method_id: &str,
        timeout: Duration,
    ) -> Result<(u64, CancelToken), HostError> {
        let mut active = lock(&self.active);
        if active.contains_key(account) {
            return Err(HostError::SignInInProgress(provider.clone()));
        }
        let generation = self.generations.fetch_add(1, Ordering::Relaxed);
        let token = CancelToken::new();
        let started = self.clock.now();
        active.insert(
            account.to_owned(),
            Active {
                generation,
                token: token.clone(),
                progress: SignInProgress {
                    method_id: method_id.to_owned(),
                    events: Vec::new(),
                    started,
                    deadline: started.checked_add(timeout).unwrap_or(started),
                    stopping: false,
                },
            },
        );
        Ok((generation, token))
    }

    fn update(&self, provider: &str, generation: u64, change: impl FnOnce(&mut SignInProgress)) {
        if let Some(active) = lock(&self.active).get_mut(provider)
            && active.generation == generation
        {
            change(&mut active.progress);
        }
    }

    fn end(&self, provider: &str, generation: u64) {
        let mut active = lock(&self.active);
        if active
            .get(provider)
            .is_some_and(|active| active.generation == generation)
        {
            active.remove(provider);
        }
    }
}

/// Ends the sign-in's entry however the call returns.
struct Ending<'a> {
    sign_ins: &'a SignIns,
    provider: &'a str,
    generation: u64,
}

impl Drop for Ending<'_> {
    fn drop(&mut self) {
        self.sign_ins.end(self.provider, self.generation);
    }
}

enum Message {
    Event(AuthEvent),
    Done(Result<AuthStatus, ModuleError>),
    /// The token fired: look at the clock again.
    Wake,
}

/// The sink the module gets: it outlives the call, so a module left behind can still emit.
struct Forward(mpsc::Sender<Message>);

impl AuthEventSink for Forward {
    fn emit(&self, event: AuthEvent) {
        let _ = self.0.send(Message::Event(event));
    }
}

/// Whether Bruk opens `url` in the browser: `https`, or `http` to this Mac only (a login's
/// localhost callback page).
fn openable(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return true;
    }
    let Some(rest) = lower.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|host| {
        authority == *host
            || authority.strip_prefix(host).is_some_and(|port| {
                port.strip_prefix(':').is_some_and(|port| {
                    !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
                })
            })
    })
}

/// Runs one sign-in for `agent`. See the [module docs](self).
pub(crate) fn run(
    sign_ins: &SignIns,
    redactors: &ActiveRedactors,
    agent: &LoadedAgent,
    mut request: SignInRequest,
    events: &dyn AuthEventSink,
    cancel: &CancelToken,
) -> Result<AuthStatus, HostError> {
    let provider = agent.descriptor.id.clone();
    let timeout_secs = *request
        .timeout_secs
        .get_or_insert(SignInRequest::DEFAULT_TIMEOUT_SECS);
    let timeout = request.timeout();
    let (generation, token) =
        sign_ins.begin(&provider, agent.account_id(), &request.method_id, timeout)?;
    let _ending = Ending {
        sign_ins,
        provider: agent.account_id(),
        generation,
    };
    // Removal may have raced registration. From here on the removal
    // call will find this token and stop it before cleaning up.
    if agent.removed() {
        return Err(ModuleError::Cancelled.into());
    }
    let (tx, rx) = mpsc::channel::<Message>();
    let _wake = {
        let tx = tx.clone();
        token.on_cancel(move || {
            let _ = tx.send(Message::Wake);
        })
    };
    // A clock that moves only when told to wakes the wait each time it does.
    let advanced: Arc<Waker> = {
        let tx = Mutex::new(tx.clone());
        Arc::new(move || {
            let _ = lock(&tx).send(Message::Wake);
        })
    };
    sign_ins.clock.on_advance(Arc::downgrade(&advanced));
    let _caller = {
        let token = token.clone();
        cancel.on_cancel(move || token.cancel())
    };
    log::info!(
        target: "bruk::modules",
        "sign_in.started agent={provider} method={} timeout_secs={timeout_secs}",
        diagnostic_id(&redactors.redact(&request.method_id))
    );
    {
        let agent = agent.clone();
        let token = token.clone();
        let sink = Forward(tx.clone());
        let done = tx;
        thread::Builder::new()
            .name(format!("bruk-agent-sign-in-{provider}"))
            .spawn(move || {
                let result = guard("signing in", || {
                    agent.provider.sign_in(&agent.ctx, request, &sink, &token)
                })
                .and_then(|result| result);
                let _ = done.send(Message::Done(result));
            })
            .map_err(|err| {
                HostError::Module(ModuleError::other(format!(
                    "couldn't start signing in: {err}"
                )))
            })?;
    }

    let clock = &sign_ins.clock;
    let deadline = clock.now().checked_add(timeout);
    let mut opened = BTreeSet::new();
    let mut timed_out = false;
    let mut give_up_at: Option<Instant> = None;
    let mut show = |event: AuthEvent| {
        // Never launch a browser from an event queued after Stop.
        if token.is_cancelled() {
            return;
        }
        let Some(event) = redactors.try_redact_value(&event) else {
            return;
        };
        let shown = present(sign_ins, event, &mut opened);
        for event in shown {
            sign_ins.update(agent.account_id(), generation, |progress| {
                if progress.events.len() == KEPT_EVENTS {
                    progress.events.remove(0);
                }
                progress.events.push(event.clone());
            });
            events.emit(event);
        }
    };
    loop {
        let now = clock.now();
        if give_up_at.is_none() {
            if !token.is_cancelled() && deadline.is_some_and(|deadline| now >= deadline) {
                timed_out = true;
                token.cancel();
            }
            if token.is_cancelled() {
                sign_ins.update(agent.account_id(), generation, |progress| {
                    progress.stopping = true;
                });
                give_up_at = Some(now + sign_ins.stop_grace);
            }
        }
        let next = give_up_at.or(deadline);
        if let Some(give_up_at) = give_up_at
            && now >= give_up_at
        {
            log::warn!(
                target: "bruk::modules",
                "sign_in.abandoned agent={provider} after_secs={} timed_out={timed_out}",
                sign_ins.stop_grace.as_secs()
            );
            return Err(stopped(timed_out, timeout_secs));
        }
        let wait = match next {
            Some(next) => clock.real_wait(next),
            None => Some(Duration::from_secs(3600)),
        };
        let message = match wait {
            Some(wait) => rx.recv_timeout(wait),
            // Until something comes, the clock moving on among it.
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match message {
            Ok(Message::Event(event)) => show(event),
            Ok(Message::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Message::Done(result)) => {
                // What the module sent just before it returned.
                while let Ok(Message::Event(event)) = rx.try_recv() {
                    show(event);
                }
                // A late success cannot revive a stopped or timed-out sign-in.
                let result = if token.is_cancelled() {
                    Err(ModuleError::Cancelled)
                } else {
                    result
                };
                // A provider's message can include a live sign-in URL or device code.
                match &result {
                    Ok(_) => {
                        log::info!(target: "bruk::modules", "sign_in.ended agent={provider} ok=true timed_out={timed_out}")
                    }
                    Err(err) => {
                        let reason = if timed_out { "timeout" } else { err.kind() };
                        log::warn!(target: "bruk::modules", "sign_in.ended agent={provider} ok=false timed_out={timed_out} err={reason}");
                    }
                }
                return match result {
                    Ok(status) => agent_reply(redactors, status),
                    Err(err) if err.is_cancelled() => Err(stopped(timed_out, timeout_secs)),
                    Err(ModuleError::Agent { error }) => {
                        Err(HostError::Agent(redactors.redact_value(error)))
                    }
                    Err(err) => Err(HostError::Module(redactors.redact_value(err))),
                };
            }
            Err(RecvTimeoutError::Disconnected) => {
                log::warn!(target: "bruk::modules", "sign_in.ended agent={provider} ok=false timed_out={timed_out} err=disconnected");
                return Err(HostError::Module(ModuleError::other(
                    "the module stopped signing in without an answer",
                )));
            }
        }
    }
}

fn stopped(timed_out: bool, timeout_secs: u64) -> HostError {
    HostError::Agent(if timed_out {
        AgentError::Timeout {
            after_secs: Some(timeout_secs),
        }
    } else {
        AgentError::Cancelled
    })
}

/// What to pass on for `event`: a page the host opens goes on as already opened, a URL Bruk won't
/// open as a line saying so, and a page it couldn't open as itself followed by why.
fn present(sign_ins: &SignIns, event: AuthEvent, opened: &mut BTreeSet<String>) -> Vec<AuthEvent> {
    let AuthEvent::OpenUrl {
        url,
        already_opened: false,
    } = &event
    else {
        return vec![event];
    };
    let Some(opener) = sign_ins.opener() else {
        return vec![event];
    };
    if !openable(url) {
        return vec![AuthEvent::Status {
            message: format!("The agent asked to open {url}, which Bruk doesn't open."),
        }];
    }
    if !opened.insert(url.clone()) {
        return vec![AuthEvent::already_opened_url(url.clone())];
    }
    match opener.open(url) {
        Ok(()) => vec![AuthEvent::already_opened_url(url.clone())],
        Err(err) => vec![
            event.clone(),
            AuthEvent::Status {
                message: format!(
                    "Bruk couldn't open your browser ({err}). Open the link to sign in."
                ),
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_and_this_macs_http_pages_are_opened() {
        assert!(openable("https://accounts.google.com/o/oauth2/auth?x=1"));
        assert!(openable("HTTPS://auth.openai.com/codex/device"));
        assert!(openable("http://localhost:1455/success"));
        assert!(openable("http://127.0.0.1/cb"));
        assert!(openable("http://[::1]:8080/cb"));
        assert!(openable("http://[::1]/cb"));
        assert!(!openable("http://localhost@example.com/login"));
        assert!(!openable("http://127.0.0.1.example.com/login"));
        assert!(!openable("http://example.com/login"));
        assert!(!openable("http://localhost.example.com/login"));
        assert!(!openable("file:///etc/passwd"));
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("x-apple.systempreferences:com.apple.preference"));
    }

    #[test]
    fn progress_reads_the_latest_of_each_kind() {
        let started = Instant::now();
        let progress = SignInProgress {
            method_id: "chat-gpt-device-code".into(),
            events: vec![
                AuthEvent::Status {
                    message: "Asking for a code".into(),
                },
                AuthEvent::DeviceCode {
                    code: "ABCD-1234".into(),
                    verification_url: "https://auth.openai.com/codex/device".into(),
                },
                AuthEvent::already_opened_url("https://auth.openai.com/codex/device"),
                AuthEvent::Status {
                    message: "Enter the code".into(),
                },
            ],
            started,
            deadline: started + Duration::from_secs(60),
            stopping: false,
        };
        assert_eq!(
            progress.device_code(),
            Some(("ABCD-1234", "https://auth.openai.com/codex/device"))
        );
        assert_eq!(
            progress.url(),
            Some(("https://auth.openai.com/codex/device", true))
        );
        assert_eq!(progress.message(), Some("Enter the code"));
        assert!(progress.time_left() <= Duration::from_secs(60));
    }
}
