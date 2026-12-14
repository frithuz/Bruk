//! Recovery starts a fresh registration. It never owns an operation, request
//! parameters, or a previous connection that could replay work on a new peer.
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{CancelToken, ModuleId};

use super::Changed;
use crate::{ModuleHost, lock};

const WINDOW: Duration = Duration::from_secs(5 * 60);
const DELAYS: [u64; 3] = [1, 2, 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartStatus {
    Scheduled { attempt: u8, delay_secs: u64 },
    Starting,
    Stopped,
}

// Keep attempts per ID, across successful connections, manual restarts and
// package changes. Charge a retry when the timer fires, never on cancellation.
#[derive(Default)]
pub(super) struct History(BTreeMap<ModuleId, Vec<Instant>>);

impl History {
    fn next(&mut self, id: &ModuleId, now: Instant) -> Option<(u8, u64)> {
        self.0.retain(|_, attempts| {
            attempts.retain(|&at| now.saturating_duration_since(at) < WINDOW);
            !attempts.is_empty()
        });
        let count = self.0.get(id).map_or(0, Vec::len);
        DELAYS.get(count).map(|&delay| (count as u8 + 1, delay))
    }

    fn record(&mut self, id: &ModuleId, now: Instant) {
        self.0.entry(id.clone()).or_default().push(now);
    }
}

// Only host-owned reasons reach the window and diagnostics. A failed
// handshake can include private guest text, as can stderr and file paths.
pub(super) enum Failure {
    Timeout,
    Disconnected,
    Launch,
}

impl Failure {
    fn reason(&self) -> (&'static str, &'static str) {
        match self {
            Self::Timeout => ("timeout", "The module stopped responding."),
            Self::Disconnected => ("disconnected", "The module disconnected unexpectedly."),
            Self::Launch => ("launch", "The module could not restart."),
        }
    }
}

impl ModuleHost {
    pub(in crate::native) fn native_stopping(&self) -> bool {
        self.is_shut_down() || self.registry.stopping.load(Ordering::Acquire)
    }

    /// Suppress recovery before quit or reset starts terminating children.
    /// The host can still finish cleanup before shutdown.
    pub fn cancel_native_restarts(&self) {
        self.registry.stopping.store(true, Ordering::Release);
        let _guard = lock(&self.toggling);
        for row in lock(&self.registry.rows).values_mut() {
            if row.status.restart.is_some() {
                row.cancel_restart();
                row.launching = false;
                row.status.revision = self.registry.next();
            }
        }
    }

    /// Request one immediate attempt on the next scan. The scan still checks
    /// approval and the installation. This doesn't replenish the automatic budget.
    pub fn restart_native(&self, id: &ModuleId) -> Result<(), String> {
        let _changes = lock(&self.registry.changes);
        let _guard = lock(&self.toggling);
        let mut rows = lock(&self.registry.rows);
        if self.native_stopping() {
            return Err("Bruk's modules are shutting down.".into());
        }
        let Some(row) = rows.get_mut(id).filter(|row| {
            matches!(
                row.status.restart,
                Some(RestartStatus::Scheduled { .. } | RestartStatus::Stopped)
            )
        }) else {
            return Err("This module is no longer waiting for a restart.".into());
        };
        row.cancel_restart();
        row.status.revision = self.registry.next();
        row.status.restart = Some(RestartStatus::Starting);
        Ok(())
    }

    // Called under toggling, after retiring the live entry or a failed launch.
    pub(super) fn recover_native(
        self: &Arc<Self>,
        id: &ModuleId,
        failure: Failure,
        changed: Changed,
    ) {
        let mut rows = lock(&self.registry.rows);
        let Some(row) = rows.get_mut(id) else { return };
        row.launching = false;
        row.active = None;
        row.status.running = false;
        if self.native_stopping() {
            return;
        }
        let (reason, message) = failure.reason();
        let safe_id = self.shared.redactors.redact(id.as_str());
        let now = self.clock.now();
        let Some((attempt, delay_secs)) = lock(&self.registry.history).next(id, now) else {
            row.status.restart = Some(RestartStatus::Stopped);
            row.status.error = Some(format!(
                "{message} Bruk stopped after three automatic attempts in five minutes. Choose Restart Module to try again."
            ));
            log::warn!(target: "bruk::modules", "module.restart_limit id={safe_id} reason={reason}");
            return;
        };
        let revision = self.registry.next();
        let deadline = now + Duration::from_secs(delay_secs);
        let clock = self.clock.clone();
        let host = Arc::downgrade(self);
        let key = id.clone();
        let stop = CancelToken::new();
        let wait = stop.clone();
        // No strong reference to the host while asleep. Dropping the host
        // cancels the timer, including when its test clock never moves again.
        if thread::Builder::new()
            .name("native module restart".into())
            .spawn(move || {
                if clock.wait_until(deadline, &wait)
                    && let Some(host) = host.upgrade()
                {
                    host.retry_native(key, revision, changed);
                }
            })
            .is_err()
        {
            row.status.restart = Some(RestartStatus::Stopped);
            row.status.error = Some(
                "Bruk could not schedule a restart. Choose Restart Module to try again.".into(),
            );
            log::warn!(target: "bruk::modules", "module.restart_unavailable id={safe_id} reason={reason}");
            return;
        }
        row.status.revision = revision;
        row.timer = Some(stop);
        row.status.restart = Some(RestartStatus::Scheduled {
            attempt,
            delay_secs,
        });
        row.status.error = Some(message.into());
        log::warn!(target: "bruk::modules", "module.restart_scheduled id={safe_id} reason={reason} attempt={attempt} delay_secs={delay_secs}");
    }

    fn retry_native(self: &Arc<Self>, id: ModuleId, revision: u64, changed: Changed) {
        {
            let _guard = lock(&self.toggling);
            let mut rows = lock(&self.registry.rows);
            let Some(row) = rows.get_mut(&id) else { return };
            if self.native_stopping()
                || row.status.revision != revision
                || row.timer.take().is_none()
            {
                return;
            }
            lock(&self.registry.history).record(&id, self.clock.now());
            row.status.restart = Some(RestartStatus::Starting);
            row.launching = true;
        }
        changed();
        self.register_native(id, revision, changed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeClock;

    #[test]
    fn only_actual_attempts_count_and_each_expires_independently_per_id() {
        let clock = FakeClock::new();
        let mut history = History::default();
        let id = ModuleId::from_static("acme.crasher");
        let other = ModuleId::from_static("acme.other");
        assert_eq!(history.next(&id, clock.now()), Some((1, 1)));
        for (attempt, seconds) in [(1, 1), (2, 2), (3, 4)] {
            assert_eq!(history.next(&id, clock.now()), Some((attempt, seconds)));
            clock.advance(Duration::from_secs(seconds));
            history.record(&id, clock.now());
        }
        assert_eq!(history.next(&id, clock.now()), None);
        assert_eq!(history.next(&other, clock.now()), Some((1, 1)));
        clock.advance(WINDOW - Duration::from_secs(7));
        assert_eq!(history.next(&id, clock.now()), None);
        // The first attempt was at second one, the next at second three.
        clock.advance(Duration::from_secs(1));
        assert_eq!(history.next(&id, clock.now()), Some((3, 4)));
        clock.advance(Duration::from_secs(2));
        assert_eq!(history.next(&id, clock.now()), Some((2, 2)));
        clock.advance(Duration::from_secs(4));
        assert_eq!(history.next(&id, clock.now()), Some((1, 1)));
    }
}
