//! The account each Bruk keeps of its work in flight (BRUK-254): every piece of work that runs off
//! the UI thread and ends by changing what the window shows, by name, and whether it is busy or
//! parked.
//!
//! Work is **busy** while it does something that ends by itself and then changes what the window
//! shows: a background job running, an event on its way to the UI thread, a run between its steps
//! or saving its end, a write to the database. It is **parked** while it waits on something outside
//! the app: a step's process or agent still running, a gate or a question waiting for a person, a
//! test's fake holding it until the test lets it go ([`wait_outside`]). Once that wait is over, the
//! work is busy again until what it led to has been applied. The app is idle when nothing is busy.
//!
//! UI tests wait for that before each step ([`WorkInFlight::wait_until_idle`]), as Espresso waits
//! on its idling resources, so a step never meets the end of work an earlier step started. A step
//! taken while work is parked can still meet what ends the wait, a step's process that ends by
//! itself, so tests hold such steps at a gate of their own.
//!
//! Each Bruk keeps its own account with the rest of its state ([`work_in_flight`]): the app opens
//! one, and tests open several side by side in one process, each waiting only for its own.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

pub use factory_types::outside::wait_outside;
use factory_types::outside::{OutsideWaits, ThreadWork};
use nsh_core::prelude::*;

/// One Bruk's account of its work in flight. Clones share it.
#[derive(Clone, Default)]
pub struct WorkInFlight(Arc<Account>);

#[derive(Default)]
struct Account {
    activities: Mutex<Activities>,
    /// Signalled on every change, so a wait for the app to be idle looks again.
    changed: Condvar,
}

#[derive(Default)]
struct Activities {
    next_id: u64,
    /// By id, which is the order they started in.
    entries: BTreeMap<u64, Entry>,
}

struct Entry {
    label: String,
    busy: bool,
    /// How many waits outside the app ([`wait_outside`]) park it, whatever `busy` says.
    outside: u32,
}

impl Entry {
    fn is_busy(&self) -> bool {
        self.busy && self.outside == 0
    }
}

impl Account {
    fn lock(&self) -> MutexGuard<'_, Activities> {
        self.activities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until nothing is busy besides the activity `besides`, for `timeout` at most.
    fn wait_until_idle(&self, besides: Option<u64>, timeout: Duration) -> Result<(), StillBusy> {
        let deadline = Instant::now() + timeout;
        let mut activities = self.lock();
        loop {
            let busy = activities.busy_besides(besides);
            if busy.is_empty() {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(StillBusy {
                    after: timeout,
                    busy,
                });
            }
            activities = self
                .changed
                .wait_timeout(activities, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Changes activity `id`'s entry, if it's still there, and says so to the waits.
    fn change(&self, id: u64, change: impl FnOnce(&mut Entry)) {
        if let Some(entry) = self.lock().entries.get_mut(&id) {
            change(entry);
        }
        self.changed.notify_all();
    }
}

impl Activities {
    fn busy(&self) -> Vec<String> {
        self.busy_besides(None)
    }

    /// What is busy besides the activity `besides`, by label.
    fn busy_besides(&self, besides: Option<u64>) -> Vec<String> {
        self.entries
            .iter()
            .filter(|(id, entry)| Some(**id) != besides && entry.is_busy())
            .map(|(_, entry)| entry.label.clone())
            .collect()
    }
}

impl WorkInFlight {
    /// Starts an activity, busy, under `label` (`run #2 (Slow): saving its end`), which a wait
    /// that never ends names. It lasts until the [`Activity`] is dropped.
    pub(crate) fn start(&self, label: impl Into<String>) -> Activity {
        self.start_as(label.into(), true)
    }

    /// [`WorkInFlight::start`], parked: work that starts by waiting on something outside the app.
    pub(crate) fn start_parked(&self, label: impl Into<String>) -> Activity {
        self.start_as(label.into(), false)
    }

    fn start_as(&self, label: String, busy: bool) -> Activity {
        let id = {
            let mut activities = self.0.lock();
            let id = activities.next_id;
            activities.next_id += 1;
            activities.entries.insert(
                id,
                Entry {
                    label,
                    busy,
                    outside: 0,
                },
            );
            id
        };
        self.0.changed.notify_all();
        Activity {
            account: Arc::clone(&self.0),
            id,
        }
    }

    /// What is busy now, by label, in the order it started.
    pub fn busy(&self) -> Vec<String> {
        self.0.lock().busy()
    }

    /// Whether nothing is busy now.
    pub fn is_idle(&self) -> bool {
        self.busy().is_empty()
    }

    /// Waits until nothing is busy, for `timeout` at most; or says what still was then. Work that
    /// is parked doesn't count. Call it off the UI thread, where the work's results are applied.
    pub fn wait_until_idle(&self, timeout: Duration) -> Result<(), StillBusy> {
        self.0.wait_until_idle(None, timeout)
    }
}

/// What a wait for the app to be idle found still busy once its time was up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StillBusy {
    /// How long it waited.
    pub after: Duration,
    /// What was busy, by label, in the order it started.
    pub busy: Vec<String>,
}

impl fmt::Display for StillBusy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Bruk was still busy after {} ms with:",
            self.after.as_millis()
        )?;
        for label in &self.busy {
            write!(f, "\n- {label}")?;
        }
        Ok(())
    }
}

impl std::error::Error for StillBusy {}

/// A piece of work in a Bruk's account, from [`WorkInFlight::start`] until it is dropped: once
/// what it did has been applied on the UI thread, or with what holds it, when the app that ran it
/// has gone.
#[must_use = "the work counts as in flight only until this is dropped"]
pub(crate) struct Activity {
    account: Arc<Account>,
    id: u64,
}

impl Activity {
    /// It is busy: it does something that ends by itself and then changes what the window shows.
    pub(crate) fn busy(&self) {
        self.set(true);
    }

    /// It is parked: it waits on something outside the app.
    pub(crate) fn park(&self) {
        self.set(false);
    }

    /// Busy when `busy`, else parked.
    pub(crate) fn set(&self, busy: bool) {
        self.account.change(self.id, |entry| entry.busy = busy);
    }

    /// Busy when `busy`, else parked, under `label` from now on.
    pub(crate) fn set_with_label(&self, busy: bool, label: String) {
        self.account.change(self.id, |entry| {
            entry.busy = busy;
            entry.label = label;
        });
    }

    /// A wait, for a worker thread, until nothing else of its Bruk is busy, for as long as it's
    /// given at most: what it still waits for then comes as the error.
    pub(crate) fn wait_for_the_rest(
        &self,
    ) -> impl FnOnce(Duration) -> Result<(), StillBusy> + Send + 'static {
        let (account, id) = (Arc::clone(&self.account), self.id);
        move |timeout| account.wait_until_idle(Some(id), timeout)
    }

    /// Whether it counts as busy now: busy, and not in a wait outside the app.
    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        self.account
            .lock()
            .entries
            .get(&self.id)
            .is_some_and(Entry::is_busy)
    }

    /// The work a thread doing this activity enters ([`ThreadWork::enter`]), for a wait outside
    /// the app on it ([`wait_outside`]) to park the activity.
    pub(crate) fn mark(&self) -> ThreadWork {
        ThreadWork::new(Arc::new(ThreadMark {
            account: Arc::clone(&self.account),
            id: self.id,
        }))
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.account.lock().entries.remove(&self.id);
        self.account.changed.notify_all();
    }
}

/// The activity a thread's work is part of, for [`wait_outside`].
struct ThreadMark {
    account: Arc<Account>,
    id: u64,
}

impl OutsideWaits for ThreadMark {
    fn waiting(&self) {
        self.account.change(self.id, |entry| entry.outside += 1);
    }

    fn waited(&self) {
        self.account.change(self.id, |entry| {
            entry.outside = entry.outside.saturating_sub(1)
        });
    }
}

/// Where a Bruk keeps its account, with the rest of its state.
#[derive(Clone, Default)]
struct ThisBruk(WorkInFlight);

/// This Bruk's account of its work in flight. Call it on the UI thread, where work starts: work on
/// a worker thread takes its activity with it. Outside an engine (a unit test of the state), each
/// call gives an account of its own, which nothing waits on.
pub fn work_in_flight() -> WorkInFlight {
    try_global::<ThisBruk>().map_or_else(WorkInFlight::default, |bruk| {
        bruk.with_untracked(|bruk| bruk.0.clone())
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    const PAUSE: Duration = Duration::from_millis(100);
    const LIMIT: Duration = Duration::from_secs(5);

    /// Waits for `work`'s app to be idle on a thread of its own: what comes on the receiver once
    /// it is, or once the wait gives up.
    fn waiting(work: &WorkInFlight, timeout: Duration) -> mpsc::Receiver<Result<(), StillBusy>> {
        let (sent, idle) = mpsc::channel();
        let work = work.clone();
        thread::spawn(move || {
            let _ = sent.send(work.wait_until_idle(timeout));
        });
        idle
    }

    #[test]
    fn the_app_is_idle_once_nothing_is_busy_and_parked_work_doesnt_count() {
        let work = WorkInFlight::default();
        assert_eq!(work.wait_until_idle(Duration::ZERO), Ok(()));

        let job = work.start("an agent's status check");
        let waiting_on_a_person = work.start_parked("run #1 (Fix): at its gate");
        assert_eq!(work.busy(), ["an agent's status check"]);
        let idle = waiting(&work, LIMIT);
        assert!(idle.recv_timeout(PAUSE).is_err(), "the check is busy");
        drop(job);
        assert_eq!(idle.recv_timeout(LIMIT).unwrap(), Ok(()));
        assert!(work.is_idle());
        drop(waiting_on_a_person);
    }

    #[test]
    fn work_waits_for_the_rest_without_waiting_for_itself() {
        let work = WorkInFlight::default();
        let reset = work.start("resetting Bruk");
        assert_eq!(reset.wait_for_the_rest()(Duration::ZERO), Ok(()));

        let run = work.start("run #1 (Fix): stopping");
        let still_busy = reset.wait_for_the_rest()(Duration::ZERO).unwrap_err();
        assert_eq!(still_busy.busy, ["run #1 (Fix): stopping"]);
        drop(run);
        assert_eq!(reset.wait_for_the_rest()(LIMIT), Ok(()));
        assert_eq!(work.busy(), ["resetting Bruk"]);
    }

    #[test]
    fn work_goes_busy_parked_and_busy_again_and_says_what_it_does() {
        let work = WorkInFlight::default();
        let run = work.start("run #2 (Slow): starting");
        assert!(run.is_busy());
        run.set_with_label(false, "run #2 (Slow): at a step".to_owned());
        assert!(!run.is_busy());
        assert!(work.is_idle());
        // Its step's end has landed: it goes on.
        run.set_with_label(true, "run #2 (Slow): saving its end".to_owned());
        assert_eq!(work.busy(), ["run #2 (Slow): saving its end"]);
        run.park();
        assert!(work.is_idle());
        run.busy();
        assert!(!work.is_idle());
        drop(run);
        assert!(work.is_idle());
    }

    #[test]
    fn a_wait_that_runs_out_names_what_is_still_busy() {
        let work = WorkInFlight::default();
        let _first = work.start("run #2 (Slow): saving its end");
        let _parked = work.start_parked("chat 'Hello': waiting on its agent");
        let _second = work.start("writing chat chat-1");
        let still = work.wait_until_idle(PAUSE).unwrap_err();
        assert_eq!(
            still.busy,
            ["run #2 (Slow): saving its end", "writing chat chat-1"]
        );
        assert_eq!(
            still.to_string(),
            "Bruk was still busy after 100 ms with:\n- run #2 (Slow): saving its end\n- writing chat chat-1"
        );
    }

    #[test]
    fn a_wait_outside_the_app_parks_the_work_of_its_thread_until_it_returns() {
        let work = WorkInFlight::default();
        let job = work.start("an agent's status check");
        let (holding, held) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let mark = job.mark();
        let worker = thread::spawn(move || {
            let _here = mark.enter();
            wait_outside(|| {
                holding.send(()).unwrap();
                released.recv().unwrap();
            });
        });
        held.recv_timeout(LIMIT).unwrap();
        // The fake holds the check: it's parked.
        assert_eq!(waiting(&work, LIMIT).recv_timeout(LIMIT).unwrap(), Ok(()));
        release.send(()).unwrap();
        worker.join().unwrap();
        // Let go, it's busy again until its answer has been applied.
        assert!(job.is_busy());
        drop(job);
        assert!(work.is_idle());

        // A thread doing no work of a Bruk's just waits.
        assert_eq!(wait_outside(|| 7), 7);
    }

    /// Each Bruk keeps its own account: tests side by side wait only for their own work.
    #[test]
    fn each_bruk_keeps_its_own_account() {
        let (ours, theirs) = (
            nsh_core::element::Runtime::default(),
            nsh_core::element::Runtime::default(),
        );
        let our_work = {
            let _entered = ours.enter();
            work_in_flight()
        };
        let their_job = {
            let _entered = theirs.enter();
            work_in_flight().start("their status check")
        };
        assert!(our_work.is_idle());
        {
            let _entered = theirs.enter();
            assert_eq!(work_in_flight().busy(), ["their status check"]);
        }
        let _entered = ours.enter();
        let our_job = work_in_flight().start("our status check");
        assert_eq!(our_work.busy(), ["our status check"]);
        drop((our_job, their_job));
    }
}
