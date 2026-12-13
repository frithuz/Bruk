//! The bookkeeping behind every child: who reaps it, when it is signalled, and the list
//! [`terminate_all_children`] walks when Bruk quits.
//!
//! Each child gets a waiter thread, which blocks until the child exits but leaves it unreaped,
//! and, while a deadline or a `SIGKILL` is due, a timer thread. The child is reaped once its
//! owner has let go of it and no `SIGKILL` is still due, so every signal reaches the child's own
//! process group and never one that has since been given its id.

use std::{
    collections::BTreeMap,
    io,
    process::{Child, ExitStatus},
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::CancelToken;

use super::sys::{self, Signal};

/// Children that haven't been reaped, by pid.
static LIVE: Mutex<BTreeMap<u32, Weak<Supervised>>> = Mutex::new(BTreeMap::new());

fn live() -> MutexGuard<'static, BTreeMap<u32, Weak<Supervised>>> {
    LIVE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Stops every child started with [`ChildCommand`](super::ChildCommand) that hasn't been reaped,
/// for when Bruk quits: each process group gets `SIGTERM`, and `SIGKILL` once `grace` has
/// passed. A child its owner has already stopped, such as a run's step that Stop ended, gets only
/// the `SIGKILL`, even once it has exited and its owner has let go of it: it is kept unreaped
/// until that `SIGKILL` is sent, so what it started in its group goes too. Blocks for up to
/// `grace`, and says which children it signalled, for the quit's log.
pub fn terminate_all_children(grace: Duration) -> TerminatedChildren {
    let listed: Vec<Arc<Supervised>> = live().values().filter_map(Weak::upgrade).collect();
    let mut terminated = TerminatedChildren::default();
    let mut children = Vec::with_capacity(listed.len());
    for child in listed {
        let mut state = child.lock();
        if state.reaped {
            terminated.reaped.push(child.pid);
            continue;
        }
        if state.term_sent.is_some() {
            terminated.already_stopping.push(child.pid);
        }
        child.terminate_locked(&mut state);
        drop(state);
        terminated.signalled.push(child.pid);
        children.push(child);
    }
    let deadline = Instant::now().checked_add(grace);
    for child in &children {
        let remaining = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let _ = child.wait_for_exit(remaining);
    }
    terminated.still_running = children
        .iter()
        .filter(|child| child.kill_now())
        .map(|child| child.pid)
        .collect();
    terminated
}

/// What [`terminate_all_children`] did, by pid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminatedChildren {
    /// The children whose process groups were sent `SIGTERM` and then `SIGKILL`, each by the
    /// quit unless its owner had already sent it.
    pub signalled: Vec<u32>,
    /// Those of [`Self::signalled`] that their owner had already sent `SIGTERM`, as a run's Stop
    /// or a timeout does, whether or not they had exited since.
    pub already_stopping: Vec<u32>,
    /// Those of [`Self::signalled`] still running once the grace period had passed.
    pub still_running: Vec<u32>,
    /// Children reaped between being listed and being signalled, which were left alone: their
    /// pids may belong to other processes by then. A child reaped before the quit isn't listed
    /// anywhere.
    pub reaped: Vec<u32>,
}

/// How the child ended, as the waiter thread saw it.
#[derive(Debug)]
enum Exit {
    Status(ExitStatus),
    /// Waiting failed, most likely because something else reaped the child.
    Lost(io::ErrorKind, String),
}

impl Exit {
    fn to_result(&self) -> io::Result<ExitStatus> {
        match self {
            Self::Status(status) => Ok(*status),
            Self::Lost(kind, message) => Err(io::Error::new(*kind, message.clone())),
        }
    }
}

/// What a wait for the child ended on.
pub(super) enum Waited {
    Exited(io::Result<ExitStatus>),
    /// The deadline passed and the child was sent `SIGTERM`.
    TimedOut,
    /// The wait's own timeout passed first, or its token was cancelled.
    Pending,
}

struct State {
    /// Kept until the child is reaped.
    child: Option<Child>,
    /// When [`ChildCommand::timeout`](super::ChildCommand::timeout) passes, from when it was
    /// armed: the child's start unless a test armed it later.
    deadline: Option<Instant>,
    exit: Option<Exit>,
    reaped: bool,
    term_sent: Option<Instant>,
    kill_sent: bool,
    timed_out: bool,
    /// The owner is done with the child: it can be reaped once it has exited.
    released: bool,
    timer_running: bool,
    /// Set by a test to keep the `SIGKILL` that is due from being sent until it lets it go:
    /// [`Supervised::hold_kill`].
    #[cfg(test)]
    holding_kill: bool,
    /// Runs just before anything waits on the child, with the state locked, so a test can act
    /// exactly while it waits: [`Supervised::on_wait`].
    #[cfg(test)]
    on_wait: Option<Box<dyn Fn() + Send>>,
}

impl State {
    /// Whether a test is holding back the `SIGKILL` that is due.
    fn kill_held(&self) -> bool {
        #[cfg(test)]
        let held = self.holding_kill;
        #[cfg(not(test))]
        let held = false;
        held
    }
}

pub(super) type ExitReport = Box<dyn FnOnce(u32, io::Result<ExitStatus>, bool) + Send>;

pub(super) struct Supervised {
    program: String,
    started: Instant,
    pid: u32,
    grace: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

impl Supervised {
    /// Takes charge of a freshly spawned child, which must lead its own process group.
    pub(super) fn start(
        child: Child,
        grace: Duration,
        timeout: Option<Duration>,
        program: String,
        report: Option<ExitReport>,
    ) -> io::Result<Arc<Self>> {
        let pid = child.id();
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let supervised = Arc::new(Self {
            pid,
            program,
            started: Instant::now(),
            grace,
            state: Mutex::new(State {
                child: Some(child),
                deadline,
                exit: None,
                reaped: false,
                term_sent: None,
                kill_sent: false,
                timed_out: false,
                released: false,
                timer_running: false,
                #[cfg(test)]
                holding_kill: false,
                #[cfg(test)]
                on_wait: None,
            }),
            changed: Condvar::new(),
        });

        // Listed before the waiter starts, so a waiter that finds the child already reaped
        // elsewhere can take it off the list again.
        live().insert(pid, Arc::downgrade(&supervised));
        let waiter = Arc::clone(&supervised);
        if let Err(err) = thread::Builder::new()
            .name("child-process-wait".to_owned())
            .spawn(move || waiter.wait_in_background(report))
        {
            // Nothing is waiting on the child yet, so it can be killed and reaped right here.
            let mut state = supervised.lock();
            sys::signal_tree(pid, Signal::Kill);
            if let Some(mut child) = state.child.take() {
                let _ = child.wait();
            }
            state.reaped = true;
            supervised.unregister();
            return Err(err);
        }

        if deadline.is_some() {
            let mut state = supervised.lock();
            if !supervised.ensure_timer(&mut state) {
                sys::signal_tree(pid, Signal::Kill);
                state.kill_sent = true;
                state.released = true;
                supervised.reap_if_done(&mut state);
                return Err(io::Error::other(
                    "couldn't start a thread to enforce the timeout",
                ));
            }
        }
        Ok(supervised)
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    pub(super) fn timed_out(&self) -> bool {
        self.lock().timed_out
    }

    /// Sends the process group `SIGTERM`, then `SIGKILL` once the grace period has passed. Does
    /// nothing once the child has been reaped or a `SIGTERM` was already sent.
    pub(super) fn terminate(self: &Arc<Self>) {
        let mut state = self.lock();
        self.terminate_locked(&mut state);
    }

    /// The owner is done with the child: stop it if it is still running, and reap it once it
    /// has exited.
    pub(super) fn release(self: &Arc<Self>) {
        let mut state = self.lock();
        state.released = true;
        if state.exit.is_none() {
            self.terminate_locked(&mut state);
        }
        self.reap_if_done(&mut state);
    }

    /// Waits up to `timeout` (forever for `None`) for the child to exit, its deadline to pass
    /// or `cancel` to be cancelled. A cancel only ends the wait if it then calls
    /// [`Supervised::wake`].
    pub(super) fn wait_event(
        &self,
        timeout: Option<Duration>,
        cancel: Option<&CancelToken>,
    ) -> Waited {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut state = self.lock();
        loop {
            if let Some(exit) = &state.exit {
                return Waited::Exited(exit.to_result());
            }
            if state.timed_out {
                return Waited::TimedOut;
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Waited::Pending;
            }
            state = match self.wait_until(state, deadline) {
                Some(state) => state,
                None => return Waited::Pending,
            };
        }
    }

    /// Waits up to `timeout` (forever for `None`) for the child to exit.
    pub(super) fn wait_for_exit(
        &self,
        timeout: Option<Duration>,
    ) -> Option<io::Result<ExitStatus>> {
        let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
        let mut state = self.lock();
        loop {
            if let Some(exit) = &state.exit {
                return Some(exit.to_result());
            }
            state = self.wait_until(state, deadline)?;
        }
    }

    /// Wakes everything waiting on the child to look again, such as at a token that has been
    /// cancelled. The state is locked first, so a wait that has just looked and is about to start
    /// doesn't miss it.
    pub(super) fn wake(&self) {
        drop(self.lock());
        self.changed.notify_all();
    }

    /// Starts counting `timeout` now, for a child whose timeout a test arms once the child is
    /// ready ([`ChildCommand::arm_timeout_on`](super::ChildCommand::arm_timeout_on)).
    #[cfg(any(test, feature = "testing"))]
    pub(super) fn arm_timeout(self: &Arc<Self>, timeout: Duration) {
        let mut state = self.lock();
        if state.reaped || state.exit.is_some() {
            return;
        }
        state.deadline = Instant::now().checked_add(timeout);
        if state.deadline.is_some() && !self.ensure_timer(&mut state) {
            self.terminate_locked(&mut state);
        }
        self.changed.notify_all();
    }

    /// Keeps the `SIGKILL` that follows a `SIGTERM` from being sent until
    /// [`Supervised::release_kill`], so a test can be sure of what happens before it.
    #[cfg(test)]
    pub(super) fn hold_kill(&self) {
        self.lock().holding_kill = true;
    }

    /// Lets the `SIGKILL` [`Supervised::hold_kill`] held back go, at once if it is overdue.
    #[cfg(test)]
    pub(super) fn release_kill(self: &Arc<Self>) {
        let mut state = self.lock();
        state.holding_kill = false;
        // The timer ends while nothing is due, so start it again to send what now is.
        self.ensure_timer(&mut state);
        self.changed.notify_all();
    }

    /// Runs `hook` just before anything waits on the child, with the state locked, so a test can
    /// act exactly while it waits.
    #[cfg(test)]
    pub(super) fn on_wait(&self, hook: impl Fn() + Send + 'static) {
        self.lock().on_wait = Some(Box::new(hook));
    }

    /// Sends `SIGKILL` now unless the child was reaped or already killed, and says whether it
    /// was still running.
    fn kill_now(&self) -> bool {
        let mut state = self.lock();
        let running = state.exit.is_none();
        if !state.reaped && !state.kill_sent {
            self.kill_group(&mut state);
            self.reap_if_done(&mut state);
            self.changed.notify_all();
        }
        running
    }

    fn kill_group(&self, state: &mut State) {
        sys::signal_tree(self.pid, Signal::Kill);
        state.kill_sent = true;
        let grace = state.term_sent.map(|at| at.elapsed()).unwrap_or_default();
        log::warn!(target: "bruk::app", "child.killed pid={} grace_ms={} leader_exited={}",
            self.pid, grace.as_millis(), state.exit.is_some());
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// One wait on the condition variable, or `None` once `deadline` has passed.
    fn wait_until<'a>(
        &self,
        state: MutexGuard<'a, State>,
        deadline: Option<Instant>,
    ) -> Option<MutexGuard<'a, State>> {
        let remaining = match deadline {
            None => None,
            Some(deadline) => Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .filter(|remaining| !remaining.is_zero())?,
            ),
        };
        #[cfg(test)]
        if let Some(on_wait) = &state.on_wait {
            on_wait();
        }
        Some(match remaining {
            None => self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            Some(remaining) => self
                .changed
                .wait_timeout(state, remaining)
                .map(|(state, _)| state)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0),
        })
    }

    fn terminate_locked(self: &Arc<Self>, state: &mut State) {
        if state.reaped || state.term_sent.is_some() {
            return;
        }
        sys::signal_tree(self.pid, Signal::Terminate);
        state.term_sent = Some(Instant::now());
        if !self.ensure_timer(state) {
            // Without a timer nothing would follow up, so don't wait for the grace period.
            self.kill_group(state);
            self.reap_if_done(state);
        }
        self.changed.notify_all();
    }

    /// Reaps the child once it has exited, its owner has released it, and no `SIGKILL` is due.
    fn reap_if_done(&self, state: &mut State) {
        let kill_due = state.term_sent.is_some() && !state.kill_sent;
        if state.reaped || !state.released || state.exit.is_none() || kill_due {
            return;
        }
        if let Some(mut child) = state.child.take() {
            let _ = child.wait();
        }
        state.reaped = true;
        self.unregister();
        self.changed.notify_all();
    }

    fn unregister(&self) {
        let mut live = live();
        if live
            .get(&self.pid)
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
        {
            live.remove(&self.pid);
        }
    }

    /// Starts the timer thread unless it is running; `false` if it couldn't be started.
    fn ensure_timer(self: &Arc<Self>, state: &mut State) -> bool {
        if state.timer_running {
            return true;
        }
        let timer = Arc::clone(self);
        let started = thread::Builder::new()
            .name("child-process-timer".to_owned())
            .spawn(move || timer.run_timer())
            .is_ok();
        state.timer_running = started;
        started
    }

    /// Sends `SIGTERM` at the deadline and `SIGKILL` once the grace period after a `SIGTERM` has
    /// passed, reaping the child when that was all it waited for. Ends when nothing is due.
    fn run_timer(self: Arc<Self>) {
        let mut state = self.lock();
        loop {
            let now = Instant::now();
            if !state.reaped {
                if let Some(deadline) = state.deadline
                    && state.exit.is_none()
                    && state.term_sent.is_none()
                    && now >= deadline
                {
                    state.timed_out = true;
                    log::warn!(target: "bruk::app", "child.timed_out program={} pid={} after_ms={}",
                        self.program, self.pid, self.started.elapsed().as_millis());
                    sys::signal_tree(self.pid, Signal::Terminate);
                    state.term_sent = Some(now);
                    self.changed.notify_all();
                }
                if let Some(term_sent) = state.term_sent
                    && !state.kill_sent
                    && !state.kill_held()
                    && term_sent
                        .checked_add(self.grace)
                        .is_some_and(|kill_at| now >= kill_at)
                {
                    self.kill_group(&mut state);
                    self.changed.notify_all();
                }
                self.reap_if_done(&mut state);
            }
            let next = if state.reaped {
                None
            } else {
                self.next_due(&state)
            };
            let Some(next) = next else {
                state.timer_running = false;
                return;
            };
            state = self
                .changed
                .wait_timeout(state, next.saturating_duration_since(now))
                .map(|(state, _)| state)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
    }

    fn next_due(&self, state: &State) -> Option<Instant> {
        let deadline = state
            .deadline
            .filter(|_| state.exit.is_none() && state.term_sent.is_none());
        let kill_at = state
            .term_sent
            .filter(|_| !state.kill_sent && !state.kill_held())
            .and_then(|term_sent| term_sent.checked_add(self.grace));
        deadline.into_iter().chain(kill_at).min()
    }

    fn wait_in_background(self: Arc<Self>, report: Option<ExitReport>) {
        let exit = self.block_until_exit();
        let mut state = self.lock();
        if let Exit::Lost(kind, _) = &exit {
            log::warn!(target: "bruk::app", "child.exit_lost program={} pid={} err={kind:?}", self.program, self.pid);
            // Its pid may already belong to another process, so never signal it again.
            state.child = None;
            state.reaped = true;
            self.unregister();
        }
        let timed_out = state.timed_out;
        let outcome = report.map(|report| (report, exit.to_result()));
        state.exit = Some(exit);
        self.reap_if_done(&mut state);
        self.changed.notify_all();
        drop(state);
        if let Some((report, status)) = outcome {
            report(self.pid, status, timed_out);
        }
    }

    #[cfg(unix)]
    fn block_until_exit(&self) -> Exit {
        match sys::wait_for_exit_unreaped(self.pid) {
            Ok(status) => Exit::Status(status),
            Err(err) => Exit::Lost(err.kind(), err.to_string()),
        }
    }

    /// Windows keeps a pid from being reused while we hold the process handle, so polling
    /// `try_wait`, which doesn't close it, is enough.
    #[cfg(not(unix))]
    #[allow(
        clippy::disallowed_methods,
        reason = "off Unix nothing says when the child exits, and waiting on it would hold the lock a kill needs, so this polls"
    )]
    fn block_until_exit(&self) -> Exit {
        loop {
            {
                let mut state = self.lock();
                match state.child.as_mut().map(Child::try_wait) {
                    Some(Ok(Some(status))) => return Exit::Status(status),
                    Some(Ok(None)) => {}
                    Some(Err(err)) => return Exit::Lost(err.kind(), err.to_string()),
                    None => {
                        return Exit::Lost(io::ErrorKind::Other, "the child is gone".to_owned());
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}
