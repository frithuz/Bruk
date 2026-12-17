//! The module host for the active Bruk folder, as runs, chats and settings pages reach it while
//! it starts (BRUK-91).
//!
//! Bruk loads its modules on a worker thread once a Bruk folder is open. Work takes the host from
//! the [`ModuleHostSlot`] when it is about to open a session rather than when it is queued, and
//! waits there while the host starts, so a run or chat started at launch runs once the agents
//! are ready instead of failing.

use std::{
    fmt,
    sync::{Arc, Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::{ModuleHost, lock};

/// How long a run, chat turn, status check or settings page waits for Bruk's agents to start
/// before saying they didn't.
pub const HOST_START_LIMIT: Duration = Duration::from_secs(30);

/// What runs, chats and settings pages say while they wait for Bruk's agents to start.
pub const STARTING_AGENTS: &str = "Starting agents\u{2026}";

/// How often a wait asks whether the work it's for was stopped.
const STOP_POLL: Duration = Duration::from_millis(100);

/// Where the module host for the active Bruk folder is kept, from the moment Bruk starts loading
/// it. Clones share it.
///
/// [`ModuleHostSlot::wait`] gives the host once it is up, waiting while it starts. While a new
/// host starts for another Bruk folder, no new work gets the old one: it waits for the new host,
/// which replaces the old one once it is up. Until then the old host stays
/// [`current`](ModuleHostSlot::current), for the sessions already open on it.
#[derive(Clone, Default)]
pub struct ModuleHostSlot {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    host: HostState,
    /// During a swap, the host being replaced.
    replacing: Option<Arc<ModuleHost>>,
    /// Counts starts, so a start that a newer one overtook doesn't put its host in place.
    starts: u64,
    stop_artifacts: bool,
}

/// Where the host stands, as [`ModuleHostSlot::state`] reads it without waiting.
#[derive(Clone, Default)]
pub enum HostState {
    /// Nothing is starting a host: no Bruk folder is open, or Bruk is quitting.
    #[default]
    NotRunning,
    /// Bruk is loading its modules, for the first time or for another Bruk folder.
    Starting,
    Ready(Arc<ModuleHost>),
    /// The host didn't start, and why.
    Failed(String),
}

impl fmt::Debug for HostState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("NotRunning"),
            Self::Starting => f.write_str("Starting"),
            Self::Ready(_) => f.write_str("Ready"),
            Self::Failed(reason) => f.debug_tuple("Failed").field(reason).finish(),
        }
    }
}

/// One start of the host, from [`ModuleHostSlot::begin_start`], ended by
/// [`ModuleHostSlot::started`] or [`ModuleHostSlot::failed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostStart(u64);

/// Why [`ModuleHostSlot::wait`] gave no host. It reads as what to tell people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostWaitError {
    /// The work it was for was stopped while it waited.
    Stopped,
    /// Nothing is starting a host.
    NotRunning,
    /// The host didn't start, and why.
    Failed(String),
    /// The host was still starting when the time limit passed.
    TimedOut(Duration),
}

impl fmt::Display for HostWaitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopped => f.write_str("Stopped while waiting for Bruk's agents to start."),
            Self::NotRunning => {
                f.write_str("Bruk's agents aren't running. Quit and reopen Bruk to start them.")
            }
            Self::Failed(reason) => write!(
                f,
                "Bruk's agents didn't start ({reason}). Quit and reopen Bruk to try again."
            ),
            Self::TimedOut(limit) => write!(
                f,
                "Bruk's agents were still starting after {}. Quit and reopen Bruk to try again.",
                seconds(*limit)
            ),
        }
    }
}

impl std::error::Error for HostWaitError {}

/// `limit` in whole seconds, rounded up.
fn seconds(limit: Duration) -> String {
    let whole = limit.as_secs() + u64::from(limit.subsec_nanos() > 0);
    match whole.max(1) {
        1 => "1 second".to_owned(),
        n => format!("{n} seconds"),
    }
}

impl ModuleHostSlot {
    /// An empty slot: nothing is starting a host yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// A slot holding `host`, already up.
    pub fn running(host: Arc<ModuleHost>) -> Self {
        let slot = Self::new();
        let start = slot.begin_start();
        slot.started(start, host);
        slot
    }

    /// Says a host is starting: from now on, work waits for it. A host that is up stays current
    /// until this one is, but no new work gets it.
    pub fn begin_start(&self) -> HostStart {
        let mut state = lock(&self.inner.state);
        state.starts += 1;
        state.stop_artifacts = false;
        let start = HostStart(state.starts);
        if let HostState::Ready(host) = std::mem::replace(&mut state.host, HostState::Starting) {
            state.replacing = Some(host.clone());
            drop(state);
            host.stop_secret_providers();
            host.stop_artifact_delivery();
            host.telemetry.stop_delivery();
        }
        start
    }

    /// Reset and profile replacement must not wait for existing agent
    /// sessions or even a pending host start to stop file delivery.
    pub fn stop_artifact_delivery(&self) {
        let host = {
            let mut state = lock(&self.inner.state);
            state.stop_artifacts = true;
            if let HostState::Ready(host) = &state.host {
                Some(host.clone())
            } else {
                state.replacing.clone()
            }
        };
        if let Some(host) = host {
            host.stop_artifact_delivery();
        }
    }

    /// A slow start must not replace the newer host's capture listener.
    pub fn can_start_artifact_delivery(&self, start: HostStart) -> bool {
        let state = lock(&self.inner.state);
        state.starts == start.0
            && matches!(state.host, HostState::Starting)
            && !state.stop_artifacts
    }

    /// Puts `host` in place once it is up, wakes the work waiting for it, and shuts down the
    /// host it replaces. A start that a newer one overtook shuts its own host down instead.
    pub fn started(&self, start: HostStart, host: Arc<ModuleHost>) {
        let retired = {
            let mut state = lock(&self.inner.state);
            if start.0 == state.starts {
                if state.stop_artifacts {
                    host.stop_artifact_delivery();
                }
                state.host = HostState::Ready(host);
                state.replacing.take()
            } else {
                Some(host)
            }
        };
        self.inner.changed.notify_all();
        if let Some(retired) = retired {
            retired.shutdown();
        }
    }

    /// Says the host didn't start, and wakes the work waiting for it, which fails with
    /// `reason`. Does nothing when a newer start overtook this one. A host being replaced stays
    /// current for the sessions open on it.
    pub fn failed(&self, start: HostStart, reason: impl Into<String>) {
        {
            let mut state = lock(&self.inner.state);
            if start.0 != state.starts {
                return;
            }
            state.host = HostState::Failed(reason.into());
        }
        self.inner.changed.notify_all();
    }

    /// [`ModuleHost::cancel_all_sessions`] on every host in the slot, for when Bruk quits: the
    /// one that is up and one being replaced. Returns how many sessions it asked.
    pub fn cancel_all_sessions(&self) -> usize {
        let hosts = {
            let state = lock(&self.inner.state);
            let host = match &state.host {
                HostState::Ready(host) => Some(Arc::clone(host)),
                _ => None,
            };
            [host, state.replacing.clone()]
        };
        hosts
            .into_iter()
            .flatten()
            .map(|host| host.cancel_all_sessions())
            .sum()
    }

    /// Shuts every host in the slot down, for when Bruk quits. Work waiting for a host, and work
    /// that asks later, gets none, and a start still loading shuts its host down when it ends.
    pub fn shutdown(&self) {
        let hosts = {
            let mut state = lock(&self.inner.state);
            state.starts += 1;
            let host = match std::mem::take(&mut state.host) {
                HostState::Ready(host) => Some(host),
                _ => None,
            };
            [host, state.replacing.take()]
        };
        self.inner.changed.notify_all();
        for host in hosts.into_iter().flatten() {
            host.shutdown();
        }
    }

    /// Where the host stands, without waiting. While a host replaces another, it is starting.
    pub fn state(&self) -> HostState {
        lock(&self.inner.state).host.clone()
    }

    /// The host that is up, without waiting. While a host replaces another, it is the old one:
    /// use it only to reach the sessions already open on it (to answer their permission prompts,
    /// say), never to open a new one.
    pub fn current(&self) -> Option<Arc<ModuleHost>> {
        let state = lock(&self.inner.state);
        match &state.host {
            HostState::Ready(host) => Some(Arc::clone(host)),
            _ => state.replacing.clone(),
        }
    }

    /// The host once it is up, waiting at most `limit` while it starts. `stopped` is asked before
    /// the wait and every tenth of a second during it, and ends the wait when it says the work was
    /// stopped.
    pub fn wait(
        &self,
        limit: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<ModuleHost>, HostWaitError> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(answer) = settled(&lock(&self.inner.state).host) {
                return answer;
            }
            // Asked with the state unlocked, and before each wait: work stopped already doesn't
            // wait at all.
            if stopped() {
                return Err(HostWaitError::Stopped);
            }
            let state = lock(&self.inner.state);
            if let Some(answer) = settled(&state.host) {
                return answer;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(HostWaitError::TimedOut(limit));
            }
            drop(
                self.inner
                    .changed
                    .wait_timeout(state, left.min(STOP_POLL))
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }
}

/// What a wait ends with in `host`'s state, or `None` while it starts.
fn settled(host: &HostState) -> Option<Result<Arc<ModuleHost>, HostWaitError>> {
    match host {
        HostState::Starting => None,
        HostState::Ready(host) => Some(Ok(Arc::clone(host))),
        HostState::NotRunning => Some(Err(HostWaitError::NotRunning)),
        HostState::Failed(reason) => Some(Err(HostWaitError::Failed(reason.clone()))),
    }
}

impl fmt::Debug for ModuleHostSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ModuleHostSlot")
            .field(&self.state())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{atomic::Ordering, mpsc},
        thread,
    };

    use super::*;
    use crate::ModuleHostConfig;

    /// Waits for the host on a thread of its own, sending on the channel it returns once it's
    /// about to wait (when it first asks whether the work was stopped).
    fn wait_on_a_thread(
        slot: &ModuleHostSlot,
    ) -> (
        thread::JoinHandle<Result<Arc<ModuleHost>, HostWaitError>>,
        mpsc::Receiver<()>,
    ) {
        let (asked, waiting) = mpsc::channel();
        let slot = slot.clone();
        let thread = thread::spawn(move || {
            slot.wait(Duration::from_secs(30), &|| {
                let _ = asked.send(());
                false
            })
        });
        (thread, waiting)
    }

    fn host(dir: &tempfile::TempDir) -> Arc<ModuleHost> {
        Arc::new(ModuleHost::start(
            ModuleHostConfig::new(dir.path().join("modules")),
            Vec::new(),
        ))
    }

    fn never() -> bool {
        false
    }

    fn no_host(answer: Result<Arc<ModuleHost>, HostWaitError>) -> HostWaitError {
        match answer {
            Ok(_) => panic!("expected no host"),
            Err(err) => err,
        }
    }

    #[test]
    fn work_waits_for_a_starting_host_and_gets_it_once_up() {
        let dir = tempfile::tempdir().unwrap();
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        assert!(matches!(slot.state(), HostState::Starting));
        assert!(slot.current().is_none());

        let (waiting, asked) = wait_on_a_thread(&slot);
        asked.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            !waiting.is_finished(),
            "the wait should last until the host is up"
        );
        let host = host(&dir);
        slot.started(start, Arc::clone(&host));
        let got = waiting.join().unwrap().unwrap();
        assert!(Arc::ptr_eq(&got, &host));
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &host));
    }

    #[test]
    fn a_wait_past_the_limit_or_a_failed_start_fails_saying_so() {
        let slot = ModuleHostSlot::new();
        assert_eq!(
            no_host(slot.wait(Duration::from_secs(30), &never)),
            HostWaitError::NotRunning
        );

        let start = slot.begin_start();
        // A limit that has passed at once, which still reads as a second.
        let err = no_host(slot.wait(Duration::ZERO, &never));
        assert_eq!(err, HostWaitError::TimedOut(Duration::ZERO));
        assert_eq!(
            err.to_string(),
            "Bruk's agents were still starting after 1 second. Quit and reopen Bruk to try again."
        );
        assert_eq!(
            HostWaitError::TimedOut(HOST_START_LIMIT).to_string(),
            "Bruk's agents were still starting after 30 seconds. Quit and reopen Bruk to try again."
        );

        slot.failed(start, "the Bruk folder can't be read");
        let err = no_host(slot.wait(Duration::from_secs(30), &never));
        assert_eq!(
            err.to_string(),
            "Bruk's agents didn't start (the Bruk folder can't be read). Quit and reopen Bruk to try again."
        );
        for err in [err, HostWaitError::NotRunning] {
            let text = err.to_string();
            assert!(
                !text.contains("CLI") && !text.contains("module host"),
                "{text}"
            );
        }
    }

    #[test]
    fn stopping_the_work_ends_its_wait() {
        let slot = ModuleHostSlot::new();
        let _start = slot.begin_start();
        let began = Instant::now();
        let err = no_host(slot.wait(Duration::from_secs(30), &|| true));
        assert_eq!(err, HostWaitError::Stopped);
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn work_started_while_another_folder_s_host_starts_waits_for_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let old = host(&dir);
        let slot = ModuleHostSlot::running(Arc::clone(&old));

        let start = slot.begin_start();
        assert!(matches!(slot.state(), HostState::Starting));
        // Sessions already open on the old host still reach it, but new work doesn't get it.
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &old));
        assert_eq!(
            no_host(slot.wait(Duration::ZERO, &never)),
            HostWaitError::TimedOut(Duration::ZERO)
        );
        assert!(!old.shut_down.load(Ordering::SeqCst));

        let new = host(&dir);
        slot.started(start, Arc::clone(&new));
        assert!(Arc::ptr_eq(
            &slot.wait(Duration::from_secs(30), &never).unwrap(),
            &new
        ));
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &new));
        assert!(
            old.shut_down.load(Ordering::SeqCst),
            "the old host shuts down"
        );
        assert!(!new.shut_down.load(Ordering::SeqCst));
    }

    #[test]
    fn a_start_overtaken_by_a_newer_one_shuts_its_host_down() {
        let dir = tempfile::tempdir().unwrap();
        let slot = ModuleHostSlot::new();
        let first = slot.begin_start();
        let second = slot.begin_start();
        assert!(!slot.can_start_artifact_delivery(first));
        assert!(slot.can_start_artifact_delivery(second));
        let newer = host(&dir);
        slot.started(second, Arc::clone(&newer));
        let older = host(&dir);
        slot.started(first, Arc::clone(&older));
        slot.failed(first, "too late");
        assert!(older.shut_down.load(Ordering::SeqCst));
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &newer));
        assert!(matches!(slot.state(), HostState::Ready(_)));
    }

    #[test]
    fn stopping_artifacts_during_start_prevents_delivery_until_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        slot.stop_artifact_delivery();
        assert!(!slot.can_start_artifact_delivery(start));
        let late = host(&dir);
        slot.started(start, late.clone());
        assert!(late.artifact_delivery_stopped());
        let next = slot.begin_start();
        assert!(slot.can_start_artifact_delivery(next));
        let fresh = host(&dir);
        slot.started(next, fresh.clone());
        assert!(!fresh.artifact_delivery_stopped());
    }

    #[test]
    fn shutting_down_wakes_the_waiting_work_and_shuts_every_host_down() {
        let dir = tempfile::tempdir().unwrap();
        let old = host(&dir);
        let slot = ModuleHostSlot::running(Arc::clone(&old));
        let start = slot.begin_start();
        let (waiting, asked) = wait_on_a_thread(&slot);
        asked.recv_timeout(Duration::from_secs(10)).unwrap();
        slot.shutdown();
        assert_eq!(no_host(waiting.join().unwrap()), HostWaitError::NotRunning);
        assert!(old.shut_down.load(Ordering::SeqCst));
        assert!(slot.current().is_none());

        // The start that was loading ends after Bruk began quitting.
        let late = host(&dir);
        slot.started(start, Arc::clone(&late));
        assert!(late.shut_down.load(Ordering::SeqCst));
        assert!(matches!(slot.state(), HostState::NotRunning));
    }
}
