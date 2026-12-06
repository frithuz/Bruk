//! Cooperative cancellation.

use std::{
    fmt,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Callback = Box<dyn FnOnce() + Send>;

/// Tells a long call that it should stop: the user pressed Stop, a deadline passed, or the app is
/// quitting.
///
/// Clones share one state; cancelling any clone cancels them all. Cancelling is permanent. Code
/// that runs for a while checks [`CancelToken::is_cancelled`] between steps, or registers a hook
/// with [`CancelToken::on_cancel`] (to send an agent its own cancel message, say) that runs the
/// moment the token is cancelled.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    next_id: u64,
    callbacks: Vec<(u64, Callback)>,
    /// Runs in [`CancelToken::wait_timeout`] just before it waits, with the state locked, so a
    /// test can cancel exactly while it waits.
    #[cfg(test)]
    on_wait: Option<Box<dyn Fn() + Send>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels the token and runs every registered hook, on this thread, once. Later calls do
    /// nothing.
    pub fn cancel(&self) {
        let callbacks = {
            let mut state = self.inner.lock();
            if self.inner.cancelled.swap(true, Ordering::SeqCst) {
                return;
            }
            std::mem::take(&mut state.callbacks)
        };
        self.inner.wake.notify_all();
        for (_, callback) in callbacks {
            callback();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Runs `callback` when the token is cancelled, or right away if it already is.
    ///
    /// The hook stays registered while the returned [`CancelRegistration`] lives; drop it once
    /// the work the hook would stop has finished. Hooks run on the thread that cancels, so keep
    /// them short and don't block in them.
    pub fn on_cancel<F>(&self, callback: F) -> CancelRegistration
    where
        F: FnOnce() + Send + 'static,
    {
        let mut state = self.inner.lock();
        if self.is_cancelled() {
            drop(state);
            callback();
            return CancelRegistration { inner: None, id: 0 };
        }
        let id = state.next_id;
        state.next_id += 1;
        state.callbacks.push((id, Box::new(callback)));
        CancelRegistration {
            inner: Some(Arc::downgrade(&self.inner)),
            id,
        }
    }

    /// Blocks until the token is cancelled or `timeout` passes, and says whether it was
    /// cancelled. Use it instead of `thread::sleep` between polls.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.inner.lock();
        loop {
            if self.is_cancelled() {
                return true;
            }
            let remaining = match deadline {
                Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                    Some(remaining) if !remaining.is_zero() => remaining,
                    _ => return false,
                },
                None => Duration::from_secs(3600),
            };
            #[cfg(test)]
            if let Some(on_wait) = &state.on_wait {
                on_wait();
            }
            state = match self.inner.wake.wait_timeout(state, remaining) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// Keeps a [`CancelToken::on_cancel`] hook registered. Dropping it unregisters the hook.
#[must_use = "dropping a CancelRegistration unregisters its hook straight away"]
pub struct CancelRegistration {
    inner: Option<Weak<Inner>>,
    id: u64,
}

impl CancelRegistration {
    /// Leaves the hook registered for as long as the token lives.
    pub fn keep(mut self) {
        self.inner = None;
    }
}

impl Drop for CancelRegistration {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take().and_then(|weak| weak.upgrade()) else {
            return;
        };
        let removed = {
            let mut state = inner.lock();
            state
                .callbacks
                .iter()
                .position(|(id, _)| *id == self.id)
                .map(|index| state.callbacks.swap_remove(index))
        };
        // The hook (and whatever it captured) is dropped here, outside the lock.
        drop(removed);
    }
}

impl fmt::Debug for CancelRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelRegistration")
            .field("id", &self.id)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        thread,
    };

    use super::*;

    #[test]
    fn cancelling_runs_each_hook_once_and_is_shared_by_clones() {
        let token = CancelToken::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let registration = token.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        let clone = token.clone();
        assert!(!clone.is_cancelled());
        clone.cancel();
        token.cancel();

        assert!(token.is_cancelled());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        drop(registration);
    }

    #[test]
    fn dropping_the_registration_unregisters_the_hook() {
        let token = CancelToken::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        drop(token.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        token.cancel();
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn kept_hooks_outlive_their_registration() {
        let token = CancelToken::new();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        token
            .on_cancel(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .keep();
        token.cancel();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn hooks_registered_after_cancelling_run_immediately() {
        let token = CancelToken::new();
        token.cancel();
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let _registration = token.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wait_timeout_wakes_on_cancel_and_times_out_otherwise() {
        let token = CancelToken::new();
        // Long enough to wait on the condition variable, which a zero timeout returns before.
        assert!(!token.wait_timeout(Duration::from_millis(1)));

        let (waiting, waits) = mpsc::channel();
        token.inner.lock().on_wait = Some(Box::new(move || {
            let _ = waiting.send(());
        }));
        let remote = token.clone();
        let canceller = thread::spawn(move || {
            // The waiter keeps the state locked until it waits, so this cancel lands while it
            // does.
            waits.recv().unwrap();
            remote.cancel();
        });
        assert!(token.wait_timeout(Duration::from_secs(3600)));
        canceller.join().unwrap();
    }
}
