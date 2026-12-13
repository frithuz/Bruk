//! Capture workflow diagnostics on only the test's calling thread. Other
//! tests in the same binary can continue to exercise the registry in parallel.
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::{cell::RefCell, sync::Once};

type Records = Vec<(Level, String)>;
thread_local! {
    static RECORDS: RefCell<Option<Records>> = const { RefCell::new(None) };
}

struct WorkflowLog;

impl Log for WorkflowLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target() == "bruk::workflow" && RECORDS.with_borrow(Option::is_some)
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            RECORDS.with_borrow_mut(|records| {
                if let Some(records) = records {
                    records.push((record.level(), record.args().to_string()));
                }
            });
        }
    }

    fn flush(&self) {}
}

pub(crate) fn capture(run: impl FnOnce()) -> Records {
    static INITIALIZE: Once = Once::new();
    INITIALIZE.call_once(|| {
        log::set_logger(&WorkflowLog).unwrap();
        log::set_max_level(LevelFilter::Trace);
    });
    let outer = RECORDS.replace(Some(vec![]));
    run();
    RECORDS.replace(outer).unwrap()
}

#[test]
fn capture_keeps_parallel_tests_and_nested_observations_separate() {
    let records = capture(|| {
        log::warn!(target: "bruk::other", "other target");
        std::thread::spawn(|| log::info!(target: "bruk::workflow", "other thread"))
            .join()
            .unwrap();
        let review = capture(|| log::trace!(target: "bruk::workflow", "review"));
        assert_eq!(review, [(Level::Trace, "review".into())]);
        log::debug!(target: "bruk::workflow", "outer");
    });
    assert_eq!(records, [(Level::Debug, "outer".into())]);
}
