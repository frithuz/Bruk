//! Work a thread does on behalf of something that keeps account of it, and the waits outside the
//! app it parks (BRUK-254).
//!
//! A Bruk keeps account of its work in flight, busy or parked: a wait for the app to be idle
//! waits for what's busy. Work that waits on something outside the app (a test's fake holding a
//! status check until the test lets it go) parks itself by running that wait in
//! [`wait_outside`], on the thread doing the work. The thread knows which work it does from the
//! [`ThreadWork`] it entered; a thread started for that work carries it along
//! ([`ThreadWork::current`], then [`ThreadWork::enter`] there).

use std::cell::RefCell;
use std::sync::Arc;

/// What keeps account of a piece of work, told when a wait outside the app starts and ends on a
/// thread doing it.
pub trait OutsideWaits: Send + Sync {
    /// A wait outside the app started: the work is parked until it ends.
    fn waiting(&self);
    /// That wait ended: the work is as it was before.
    fn waited(&self);
}

/// The work a thread does, for [`wait_outside`] to park.
#[derive(Clone)]
pub struct ThreadWork(Arc<dyn OutsideWaits>);

thread_local! {
    static ON_THIS_THREAD: RefCell<Option<ThreadWork>> = const { RefCell::new(None) };
}

impl ThreadWork {
    pub fn new(account: Arc<dyn OutsideWaits>) -> Self {
        Self(account)
    }

    /// The work this thread does, for a thread it starts for it to carry along.
    pub fn current() -> Option<Self> {
        ON_THIS_THREAD.with(|on| on.borrow().clone())
    }

    /// Has this thread do this work, for [`wait_outside`], until what this returns is dropped.
    pub fn enter(self) -> OnThisThread {
        OnThisThread(ON_THIS_THREAD.with(|on| on.borrow_mut().replace(self)))
    }
}

/// The work this thread does, until dropped: then the work it did before, if any.
#[must_use = "the thread does the work only while this is held"]
pub struct OnThisThread(Option<ThreadWork>);

impl Drop for OnThisThread {
    fn drop(&mut self) {
        let before = self.0.take();
        ON_THIS_THREAD.with(|on| *on.borrow_mut() = before);
    }
}

/// Runs `wait`, which waits on something outside the app, with the work this thread does parked
/// meanwhile ([`ThreadWork`]): a test's fake that holds a status check, an install or a module
/// starting until the test lets it go. On a thread doing no such work, it just runs `wait`.
///
/// The work is busy again only once `wait` has returned, a moment after whatever ends it: a test
/// that lets its fake go waits for the fake to say it has before it waits for the app to be idle.
pub fn wait_outside<T>(wait: impl FnOnce() -> T) -> T {
    let Some(work) = ThreadWork::current() else {
        return wait();
    };
    work.0.waiting();
    // Ended whatever ends the wait, a panic in it included.
    struct Waited(ThreadWork);
    impl Drop for Waited {
        fn drop(&mut self) {
            self.0.0.waited();
        }
    }
    let _waited = Waited(work);
    wait()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Waits(Mutex<Vec<&'static str>>);

    impl OutsideWaits for Waits {
        fn waiting(&self) {
            self.0.lock().unwrap().push("waiting");
        }
        fn waited(&self) {
            self.0.lock().unwrap().push("waited");
        }
    }

    #[test]
    fn a_wait_outside_tells_the_work_its_thread_does_and_a_thread_it_starts_carries_it() {
        assert_eq!(wait_outside(|| 1), 1, "a thread doing no work just waits");
        let waits = Arc::new(Waits::default());
        let entered = ThreadWork::new(waits.clone()).enter();
        assert_eq!(wait_outside(|| 2), 2);
        let carried = ThreadWork::current();
        std::thread::spawn(move || {
            let _here = carried.map(ThreadWork::enter);
            wait_outside(|| ());
        })
        .join()
        .unwrap();
        drop(entered);
        assert!(ThreadWork::current().is_none());
        assert_eq!(
            *waits.0.lock().unwrap(),
            ["waiting", "waited", "waiting", "waited"]
        );
    }
}
