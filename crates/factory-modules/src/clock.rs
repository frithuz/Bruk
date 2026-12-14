//! The clock the host reads and waits on for its own timeouts: a turn's quiet timeout and the grace
//! after it (BRUK-116), a sign-in's timeout and the grace after Cancel (BRUK-19), and native
//! module restart delays and attempt windows (BRUK-544). It's the
//! system's monotonic clock, or in tests a [`FakeClock`] that moves only when told to, so a test
//! of a timeout neither sleeps nor races the clock.

use std::{
    fmt,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

#[cfg(any(test, feature = "testing"))]
use std::sync::Mutex;

/// What a wait on a [`Clock`] gives it to be woken each time the clock moves on
/// ([`Clock::on_advance`]).
pub(crate) type Waker = dyn Fn() + Send + Sync;

/// A monotonic clock the host reads and waits on.
///
/// A wait for the clock to read some instant blocks for [`Clock::real_wait`] at most, then looks
/// again, and registers a [`Waker`] with [`Clock::on_advance`] so that a clock that moves only
/// when told to wakes it when it does.
pub(crate) trait Clock: Send + Sync {
    /// Now, on this clock.
    fn now(&self) -> Instant;

    /// How long a wait for this clock to read `deadline` blocks, in real time, before it looks
    /// again: what is left until then on the system's clock, and `None` (until woken) on one that
    /// moves only when told to.
    fn real_wait(&self, deadline: Instant) -> Option<Duration>;

    /// Calls `wake` each time the clock moves on, for as long as it lives. The system's clock never
    /// calls it: its waits wake by themselves.
    fn on_advance(&self, wake: Weak<Waker>);
}

/// The system's monotonic clock.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn real_wait(&self, deadline: Instant) -> Option<Duration> {
        Some(deadline.saturating_duration_since(Instant::now()))
    }

    fn on_advance(&self, _wake: Weak<Waker>) {}
}

/// The clock a host or a turn uses: the system's unless a test gave it a [`FakeClock`].
#[derive(Clone)]
pub(crate) struct SharedClock(Arc<dyn Clock>);

impl SharedClock {
    /// Wait on a dedicated worker until the deadline, or return false when cancelled.
    /// Register first so an advance between the time check and the wait isn't lost.
    pub(crate) fn wait_until(
        &self,
        deadline: Instant,
        stop: &factory_module_api::CancelToken,
    ) -> bool {
        let worker = std::thread::current();
        let wake: Arc<Waker> = Arc::new(move || worker.unpark());
        self.on_advance(Arc::downgrade(&wake));
        let _cancel = stop.on_cancel(move || wake());
        while !stop.is_cancelled() {
            if self.now() >= deadline {
                return true;
            }
            match self.real_wait(deadline) {
                Some(left) => std::thread::park_timeout(left),
                None => std::thread::park(),
            }
        }
        false
    }
}

impl Default for SharedClock {
    fn default() -> Self {
        Self(Arc::new(SystemClock))
    }
}

impl fmt::Debug for SharedClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedClock")
    }
}

impl std::ops::Deref for SharedClock {
    type Target = dyn Clock;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

#[cfg(any(test, feature = "testing"))]
impl From<FakeClock> for SharedClock {
    fn from(clock: FakeClock) -> Self {
        Self(Arc::new(clock))
    }
}

/// A clock for tests that moves only when [`FakeClock::advance`] says so, waking every wait on it.
/// Clones share it.
///
/// Give it to a session's quiet timeout with
/// [`SessionRequest::with_clock`](crate::SessionRequest::with_clock), which the subagents opened
/// from clones of the request share, and to the host's sign-ins, and the quiet timeouts of
/// sessions given none of their own, with
/// [`ModuleHostConfig::with_clock`](crate::ModuleHostConfig::with_clock). Move it on only once what
/// the wait counts from has happened (the agent's last event, say), as a wait counts from the
/// clock's reading when it starts.
///
/// Built with the `testing` feature, or in this crate's own tests.
#[cfg(any(test, feature = "testing"))]
#[derive(Clone)]
pub struct FakeClock(Arc<FakeState>);

#[cfg(any(test, feature = "testing"))]
struct FakeState {
    now: Mutex<Instant>,
    wakers: Mutex<Vec<Weak<Waker>>>,
}

#[cfg(any(test, feature = "testing"))]
impl FakeClock {
    /// A clock that reads the system's time now, until it's moved on.
    pub fn new() -> Self {
        Self(Arc::new(FakeState {
            now: Mutex::new(Instant::now()),
            wakers: Mutex::new(Vec::new()),
        }))
    }

    /// Now, on this clock.
    pub fn now(&self) -> Instant {
        *crate::lock(&self.0.now)
    }

    /// Moves the clock on by `by`, and wakes every wait on it to look at it again.
    pub fn advance(&self, by: Duration) {
        {
            let mut now = crate::lock(&self.0.now);
            *now += by;
        }
        let wakers: Vec<Arc<Waker>> = {
            let mut wakers = crate::lock(&self.0.wakers);
            wakers.retain(|wake| wake.strong_count() > 0);
            wakers.iter().filter_map(Weak::upgrade).collect()
        };
        for wake in wakers {
            wake();
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Default for FakeClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "testing"))]
impl fmt::Debug for FakeClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeClock")
            .field("now", &self.now())
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "testing"))]
impl Clock for FakeClock {
    fn now(&self) -> Instant {
        FakeClock::now(self)
    }

    fn real_wait(&self, _deadline: Instant) -> Option<Duration> {
        None
    }

    fn on_advance(&self, wake: Weak<Waker>) {
        let mut wakers = crate::lock(&self.0.wakers);
        wakers.retain(|wake| wake.strong_count() > 0);
        wakers.push(wake);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn a_fake_clock_moves_only_when_told_and_wakes_the_waits_still_there() {
        let clock = FakeClock::new();
        let start = clock.now();
        assert_eq!(Clock::real_wait(&clock, start), None);
        let woken = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Waker> = {
            let woken = Arc::clone(&woken);
            Arc::new(move || {
                woken.fetch_add(1, Ordering::SeqCst);
            })
        };
        clock.on_advance(Arc::downgrade(&wake));
        clock.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), start + Duration::from_secs(5));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        // A wait that has gone isn't woken.
        drop(wake);
        clock.advance(Duration::from_secs(1));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        assert_eq!(SharedClock::from(clock.clone()).now(), clock.now());
    }

    #[test]
    fn the_system_clock_waits_for_what_is_left() {
        let clock = SystemClock;
        assert_eq!(clock.real_wait(clock.now()), Some(Duration::ZERO));
        assert!(
            clock
                .real_wait(clock.now() + Duration::from_secs(60))
                .is_some_and(|left| left > Duration::from_secs(50))
        );
    }
}
