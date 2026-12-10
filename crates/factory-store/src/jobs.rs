//! Running work off the UI thread: one-shot worker threads whose answers come back to the UI
//! thread, and channels that bring a worker's stream of events there.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use nsh_core::prelude::*;

use crate::jitter;

pub(crate) struct ThreadOneshot<T> {
    state: Arc<Mutex<(Option<T>, Option<Waker>)>>,
}

impl<T> Future for ThreadOneshot<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.state.lock().expect("oneshot lock poisoned");
        if let Some(value) = guard.0.take() {
            Poll::Ready(value)
        } else {
            guard.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Work a worker thread ran panicked, so it has no answer. The panic hook has logged the panic,
/// with where it happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkerPanicked;

impl std::fmt::Display for WorkerPanicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bruk hit an unexpected error")
    }
}

/// Runs `work`, catching a panic in it, so whatever waits on a worker thread always gets an answer
/// and can clear what it set while it waited (a busy flag, a save in progress).
pub(crate) fn catch_worker_panic<T>(work: impl FnOnce() -> T) -> Result<T, WorkerPanicked> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|_| WorkerPanicked)
}

/// A worker's answer that is a `Result` of its own, with its error, or a panic in the work, as
/// the text to show.
pub(crate) fn flatten_worker_result<T, E: std::fmt::Display>(
    answer: Result<Result<T, E>, WorkerPanicked>,
) -> Result<T, String> {
    match answer {
        Ok(result) => result.map_err(|err| err.to_string()),
        Err(panicked) => Err(panicked.to_string()),
    }
}

/// Runs `work` on a thread of its own. The future resolves with what it returns, or with
/// [`WorkerPanicked`] if it panicked, so a caller never waits forever on work that panicked.
pub(crate) fn spawn_blocking_task<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> ThreadOneshot<Result<T, WorkerPanicked>> {
    let state = Arc::new(Mutex::new((None, None::<Waker>)));
    let shared = state.clone();
    std::thread::spawn(move || {
        let result = catch_worker_panic(work);
        let waker = {
            let mut guard = shared.lock().expect("oneshot lock poisoned");
            guard.0 = Some(result);
            guard.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    });
    ThreadOneshot { state }
}

/// Runs `work` on a worker thread and `done` with its answer on the UI thread, or with
/// [`WorkerPanicked`] if the work panicked, so whatever the caller set while it waited (a busy
/// flag, a save in progress) is always cleared. The job belongs to no view: it finishes even if
/// the view that started it has gone. It counts as running for [`wait_for_background_jobs`]
/// until `done` has returned. Stress runs pause the answer before it's handed back (`jitter`).
pub(crate) fn run_in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Result<T, WorkerPanicked>) + 'static,
) {
    let job = BackgroundJob::start();
    Owner::detached().run(|| {
        spawn(async move {
            let _job = job;
            let answer = spawn_blocking_task(move || {
                let answer = work();
                jitter::pause(jitter::Point::JobAnswer);
                answer
            });
            done(answer.await);
        });
    });
}

/// How many background jobs ([`run_in_background`]) are running in the process, for
/// [`wait_for_background_jobs`].
struct BackgroundJobs {
    running: Mutex<usize>,
    /// Signalled when the last job running ends.
    idle: Condvar,
}

static BACKGROUND_JOBS: BackgroundJobs = BackgroundJobs {
    running: Mutex::new(0),
    idle: Condvar::new(),
};

fn running_jobs() -> MutexGuard<'static, usize> {
    BACKGROUND_JOBS
        .running
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A background job running, from [`BackgroundJob::start`] until it's dropped: once its answer
/// has been applied on the UI thread, or with its task, when the app that ran it has gone.
#[must_use = "the job counts as running until this is dropped"]
pub(crate) struct BackgroundJob(());

impl BackgroundJob {
    pub(crate) fn start() -> Self {
        *running_jobs() += 1;
        Self(())
    }
}

impl Drop for BackgroundJob {
    fn drop(&mut self) {
        let mut running = running_jobs();
        *running = running.saturating_sub(1);
        if *running == 0 {
            BACKGROUND_JOBS.idle.notify_all();
        }
    }
}

/// Waits until no background job is running: every piece of work started on a worker thread with
/// its answer to apply on the UI thread (an agent's status check, a settings page read or saved,
/// secrets deleted, a wait for Bruk's agents to start) has finished and had its answer applied,
/// and so have the jobs those answers started. Runs, chat turns, and installs and sign-ins being
/// followed aren't such jobs. Every Bruk open in the process counts, so tests that open several
/// side by side wait for them all. For tests, to settle what a change started before looking at
/// what it did. Call it off the UI thread, where the answers are applied.
pub fn wait_for_background_jobs() {
    let mut running = running_jobs();
    while *running > 0 {
        running = BACKGROUND_JOBS
            .idle
            .wait(running)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// [`wait_for_background_jobs`], for `timeout` at most: false if a job was still running then,
/// as one a test's fake holds until the test lets it go.
pub fn wait_for_background_jobs_within(timeout: std::time::Duration) -> bool {
    let (running, _) = BACKGROUND_JOBS
        .idle
        .wait_timeout_while(running_jobs(), timeout, |running| *running > 0)
        .unwrap_or_else(PoisonError::into_inner);
    *running == 0
}

/// The usual background job on a piece of state, run with [`run_in_background`]: `start` marks
/// the job as running (a busy flag, a status line) and gives the work to do, or `None` to leave
/// it (one is running already, say); `finish` clears what `start` set and applies the answer.
/// Each is one update of `signal`, so nothing that draws the state sees half of either.
pub(crate) fn run_job<S, T, W>(
    signal: Signal<S>,
    start: impl FnOnce(&mut S) -> Option<W>,
    finish: impl FnOnce(&mut S, Result<T, WorkerPanicked>) + 'static,
) where
    S: Clone + 'static,
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
{
    let mut work = None;
    signal.update(|s| work = start(s));
    if let Some(work) = work {
        run_in_background(work, move |answer| signal.update(|s| finish(s, answer)));
    }
}

struct ThreadChannelState<T> {
    items: std::collections::VecDeque<T>,
    closed: bool,
    waker: Option<Waker>,
}

pub(crate) struct ThreadChannelTx<T>(Arc<Mutex<ThreadChannelState<T>>>);

impl<T> Clone for ThreadChannelTx<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> ThreadChannelTx<T> {
    /// Sends `item`, unless the channel is closed. Stress runs pause before it's sent, as they do
    /// in [`ThreadChannelTx::send_all`] (`jitter`).
    pub(crate) fn send(&self, item: T) {
        jitter::pause(jitter::Point::HandToUi);
        let waker = {
            let mut guard = self.0.lock().expect("channel lock poisoned");
            if guard.closed {
                return;
            }
            guard.items.push_back(item);
            guard.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Sends every item of `items` at once, waking the receiver once. False, sending nothing,
    /// once the channel is closed or its receiver gone.
    fn send_all(&self, items: impl IntoIterator<Item = T>) -> bool {
        jitter::pause(jitter::Point::HandToUi);
        let waker = {
            let mut guard = self.0.lock().expect("channel lock poisoned");
            if guard.closed {
                return false;
            }
            guard.items.extend(items);
            guard.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }

    /// Whether nothing takes what's sent any more: the channel was closed or its receiver has
    /// gone.
    pub(crate) fn is_closed(&self) -> bool {
        self.0.lock().expect("channel lock poisoned").closed
    }

    pub(crate) fn close(&self) {
        let waker = {
            let mut guard = self.0.lock().expect("channel lock poisoned");
            guard.closed = true;
            guard.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pub(crate) struct ThreadChannelRx<T>(Arc<Mutex<ThreadChannelState<T>>>);

impl<T> ThreadChannelRx<T> {
    pub(crate) fn next(&self) -> ThreadChannelNext<'_, T> {
        ThreadChannelNext(self)
    }

    /// Everything sent and not yet received, once there is something; `None` once the channel
    /// is closed and empty.
    pub(crate) fn next_batch(&self) -> ThreadChannelBatch<'_, T> {
        ThreadChannelBatch(self)
    }
}

impl<T> Drop for ThreadChannelRx<T> {
    /// Nothing takes what's sent any more: senders find the channel closed.
    fn drop(&mut self) {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.closed = true;
        guard.items.clear();
    }
}

pub(crate) struct ThreadChannelBatch<'a, T>(&'a ThreadChannelRx<T>);

impl<T> Future for ThreadChannelBatch<'_, T> {
    type Output = Option<Vec<T>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.0.0.lock().expect("channel lock poisoned");
        if !guard.items.is_empty() {
            Poll::Ready(Some(guard.items.drain(..).collect()))
        } else if guard.closed {
            Poll::Ready(None)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

pub(crate) struct ThreadChannelNext<'a, T>(&'a ThreadChannelRx<T>);

impl<T> Future for ThreadChannelNext<'_, T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut guard = self.0.0.lock().expect("channel lock poisoned");
        if let Some(item) = guard.items.pop_front() {
            Poll::Ready(Some(item))
        } else if guard.closed {
            Poll::Ready(None)
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

pub(crate) fn thread_channel<T>() -> (ThreadChannelTx<T>, ThreadChannelRx<T>) {
    let shared = Arc::new(Mutex::new(ThreadChannelState {
        items: std::collections::VecDeque::new(),
        closed: false,
        waker: None,
    }));
    (ThreadChannelTx(shared.clone()), ThreadChannelRx(shared))
}

/// Hands what `rx` receives to a task on the UI thread, from one thread of its own that waits
/// on it, so that a stream of events doesn't start a thread for each one. A burst of them goes
/// over at once ([`ThreadChannelRx::next_batch`]). The channel closes once every sender has
/// gone; the thread ends then, or once nothing takes what it hands over.
pub(crate) fn forward_to_ui<T: Send + 'static>(
    rx: std::sync::mpsc::Receiver<T>,
) -> ThreadChannelRx<T> {
    let (tx, out) = thread_channel();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            if !tx.send_all(std::iter::once(first).chain(rx.try_iter())) {
                return;
            }
        }
        tx.close();
    });
    out
}
