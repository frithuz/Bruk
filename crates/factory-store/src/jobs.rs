//! Running work off the UI thread: one-shot worker threads whose answers come back to the UI
//! thread, and channels that bring a worker's stream of events there. Both are in the Bruk's work
//! in flight ([`crate::in_flight`]) until what they bring has been applied.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

use nsh_core::prelude::*;

use crate::in_flight::{Activity, work_in_flight};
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
/// the view that started it has gone. It is busy in this Bruk's work in flight, under `label`,
/// until `done` has returned; a wait outside the app on its worker thread ([`wait_outside`],
/// a test's fake holding it) parks it meanwhile. Stress runs pause the answer before it's handed
/// back (`jitter`). Call it on the UI thread.
///
/// [`wait_outside`]: crate::in_flight::wait_outside
pub(crate) fn run_in_background<T: Send + 'static>(
    label: impl Into<String>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Result<T, WorkerPanicked>) + 'static,
) {
    run_as(work_in_flight().start(label), work, done);
}

/// [`run_in_background`] as the activity `job`, for work that needs to tell itself from the rest
/// of what its Bruk does ([`Activity::wait_for_the_rest`]).
pub(crate) fn run_as<T: Send + 'static>(
    job: Activity,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(Result<T, WorkerPanicked>) + 'static,
) {
    let mark = job.mark();
    Owner::detached().run(|| {
        spawn(async move {
            let _job = job;
            let answer = spawn_blocking_task(move || {
                let _here = mark.enter();
                let answer = work();
                jitter::pause(jitter::Point::JobAnswer);
                answer
            });
            done(answer.await);
        });
    });
}

/// The usual background job on a piece of state, run with [`run_in_background`] under `label`:
/// `start` marks the job as running (a busy flag, a status line) and gives the work to do, or
/// `None` to leave it (one is running already, say); `finish` clears what `start` set and applies
/// the answer. Each is one update of `signal`, so nothing that draws the state sees half of either.
pub(crate) fn run_job<S, T, W>(
    signal: Signal<S>,
    label: impl Into<String>,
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
        run_in_background(label, work, move |answer| {
            signal.update(|s| finish(s, answer));
        });
    }
}

struct ThreadChannelState<T> {
    items: std::collections::VecDeque<T>,
    closed: bool,
    waker: Option<Waker>,
    /// How many items sent haven't been applied yet: those waiting in `items`, and those taken
    /// whose [`Landing`] hasn't been dropped.
    in_flight: usize,
}

/// A channel that brings what worker threads send to a task on the UI thread. What it carries is
/// in this Bruk's work in flight: busy from when it's sent until the task has applied it (its
/// [`Landing`] is dropped), and parked while nothing is on its way.
struct ThreadChannel<T> {
    state: Mutex<ThreadChannelState<T>>,
    on_its_way: Activity,
}

impl<T> ThreadChannel<T> {
    fn lock(&self) -> MutexGuard<'_, ThreadChannelState<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts `count` more items on their way, under the lock of `state`.
    fn sent(&self, state: &mut ThreadChannelState<T>, count: usize) {
        if count == 0 {
            return;
        }
        if state.in_flight == 0 {
            self.on_its_way.busy();
        }
        state.in_flight += count;
    }

    /// Counts `count` items as applied, or as never to be, under the lock of `state`.
    fn landed(&self, state: &mut ThreadChannelState<T>, count: usize) {
        if count == 0 {
            return;
        }
        state.in_flight = state.in_flight.saturating_sub(count);
        if state.in_flight == 0 {
            self.on_its_way.park();
        }
    }
}

/// Items a [`ThreadChannelRx`] gave, counted as on their way to the window until this is dropped:
/// keep it until what they change has been applied.
#[must_use = "the items count as on their way to the window until this is dropped"]
pub(crate) struct Landing<T> {
    channel: Arc<ThreadChannel<T>>,
    count: usize,
}

impl<T> Drop for Landing<T> {
    fn drop(&mut self) {
        let mut state = self.channel.lock();
        self.channel.landed(&mut state, self.count);
    }
}

pub(crate) struct ThreadChannelTx<T>(Arc<ThreadChannel<T>>);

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
            let mut state = self.0.lock();
            if state.closed {
                return;
            }
            state.items.push_back(item);
            self.0.sent(&mut state, 1);
            state.waker.take()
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
            let mut state = self.0.lock();
            if state.closed {
                return false;
            }
            let before = state.items.len();
            state.items.extend(items);
            let count = state.items.len() - before;
            self.0.sent(&mut state, count);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }

    /// Whether nothing takes what's sent any more: the channel was closed or its receiver has
    /// gone.
    pub(crate) fn is_closed(&self) -> bool {
        self.0.lock().closed
    }

    pub(crate) fn close(&self) {
        let waker = {
            let mut state = self.0.lock();
            state.closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

pub(crate) struct ThreadChannelRx<T>(Arc<ThreadChannel<T>>);

impl<T> ThreadChannelRx<T> {
    /// The next item sent, with its [`Landing`]; `None` once the channel is closed and empty.
    pub(crate) fn next(&self) -> ThreadChannelNext<'_, T> {
        ThreadChannelNext(self)
    }

    /// Everything sent and not yet received, once there is something, with its [`Landing`];
    /// `None` once the channel is closed and empty.
    pub(crate) fn next_batch(&self) -> ThreadChannelBatch<'_, T> {
        ThreadChannelBatch(self)
    }

    fn landing(&self, count: usize) -> Landing<T> {
        Landing {
            channel: Arc::clone(&self.0),
            count,
        }
    }
}

impl<T> Drop for ThreadChannelRx<T> {
    /// Nothing takes what's sent any more: senders find the channel closed, and what was waiting
    /// is no longer on its way.
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.closed = true;
        let dropped = state.items.len();
        state.items.clear();
        self.0.landed(&mut state, dropped);
    }
}

pub(crate) struct ThreadChannelBatch<'a, T>(&'a ThreadChannelRx<T>);

impl<T> Future for ThreadChannelBatch<'_, T> {
    type Output = Option<(Vec<T>, Landing<T>)>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let rx = self.0;
        let mut state = rx.0.lock();
        if !state.items.is_empty() {
            let items: Vec<T> = state.items.drain(..).collect();
            drop(state);
            let landing = rx.landing(items.len());
            Poll::Ready(Some((items, landing)))
        } else if state.closed {
            Poll::Ready(None)
        } else {
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

pub(crate) struct ThreadChannelNext<'a, T>(&'a ThreadChannelRx<T>);

impl<T> Future for ThreadChannelNext<'_, T> {
    type Output = Option<(T, Landing<T>)>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let rx = self.0;
        let mut state = rx.0.lock();
        if let Some(item) = state.items.pop_front() {
            drop(state);
            Poll::Ready(Some((item, rx.landing(1))))
        } else if state.closed {
            Poll::Ready(None)
        } else {
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// A channel to a task on the UI thread, whose items are in this Bruk's work in flight under
/// `label` while they're on their way (`run #2 (Slow): events on their way to the window`). Call
/// it on the UI thread.
pub(crate) fn thread_channel<T>(
    label: impl Into<String>,
) -> (ThreadChannelTx<T>, ThreadChannelRx<T>) {
    let shared = Arc::new(ThreadChannel {
        state: Mutex::new(ThreadChannelState {
            items: std::collections::VecDeque::new(),
            closed: false,
            waker: None,
            in_flight: 0,
        }),
        on_its_way: work_in_flight().start_parked(label),
    });
    (ThreadChannelTx(shared.clone()), ThreadChannelRx(shared))
}

/// Hands what `rx` receives to a task on the UI thread, from one thread of its own that waits
/// on it, so that a stream of events doesn't start a thread for each one. A burst of them goes
/// over at once ([`ThreadChannelRx::next_batch`]), busy in this Bruk's work in flight under
/// `label` from when this thread takes it until it has been applied. The channel closes once every
/// sender has gone; the thread ends then, or once nothing takes what it hands over. Call it on the
/// UI thread.
pub(crate) fn forward_to_ui<T: Send + 'static>(
    rx: std::sync::mpsc::Receiver<T>,
    label: impl Into<String>,
) -> ThreadChannelRx<T> {
    let (tx, out) = thread_channel(label);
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
