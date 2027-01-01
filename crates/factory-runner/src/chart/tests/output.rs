//! Exercise real dispatch, buffering and recovery with faults in just the
//! result sink, and with an unavailable checkpoint as well.
use super::*;
use factory_workflows::output::{Chunk, Failure, Sink};
use std::sync::atomic::{AtomicBool, Ordering};

const COMMANDS: &str = r#"
id: test
initial: publish
states:
  publish:
    invoke:
      id: publish
      src: bruk.shell
      input: {command: "printf x >> published; printf ok"}
      onDone: {target: after}
  after:
    invoke: {id: after, src: bruk.shell, input: {command: "echo finished > next"}, onDone: {target: done}}
  done: {type: final}
"#;

#[derive(Default)]
struct Faults {
    fail: AtomicBool,
    checkpoint: AtomicBool,
    slow: AtomicBool,
    seen: Mutex<usize>,
    received: Mutex<Vec<Chunk>>,
}

impl Sink for Faults {
    #[allow(
        clippy::disallowed_methods,
        reason = "simulate slow synchronous disk writes"
    )]
    fn write(&self, _: &str, chunk: Chunk) -> Result<(), Failure> {
        self.received.lock().unwrap().push(chunk);
        *self.seen.lock().unwrap() += 1;
        if self.slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(40));
        }
        self.retry("")
    }
    fn retry(&self, _: &str) -> Result<(), Failure> {
        if self.fail.load(Ordering::SeqCst) {
            Err(Failure::DiskFull)
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Profile {
    store: Arc<Memory>,
    faults: Arc<Faults>,
}
impl Store for Profile {
    fn output(&self, _run: &str) -> Option<Arc<dyn Sink>> {
        Some(self.faults.clone())
    }
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        if journal.checkpoint().host().storage.is_some()
            && self.faults.checkpoint.load(Ordering::SeqCst)
        {
            return Err("disk full".into());
        }
        self.store.commit(journal, events)
    }
}

impl Profile {
    fn run(self: &Arc<Self>, dir: &Path) -> (RunExecutionState, String) {
        let (req, mut launch) = launch_for(dir, COMMANDS, &self.store);
        launch.store = self.clone();
        launch.journal = self.store.0.lock().unwrap().last().cloned();
        let events = launch_events(req, launch);
        let Some(RunnerEvent::RunFinished {
            status, summary, ..
        }) = events.last()
        else {
            panic!("no end")
        };
        (*status, summary.clone())
    }
}

#[test]
fn disk_full_does_not_repeat_the_effect_or_start_another_step() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Arc::new(Profile::default());
    profile.faults.fail.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        let (state, summary) = profile.run(dir.path());
        assert_eq!(state, RunExecutionState::Paused, "{summary}");
        assert!(
            summary.contains("disk is full")
                && summary.contains("step 1")
                && summary.contains("Resume"),
            "{summary}"
        );
        assert!(!summary.contains("after you quit"));
        let journal = profile.store.0.lock().unwrap().last().unwrap().clone();
        journal.verify().unwrap();
        assert_eq!(journal.phase(), Phase::Paused);
        assert!(journal.issued().is_empty());
        assert_eq!(journal.checkpoint().host().buffered.len(), 1);
        assert_eq!(std::fs::read(dir.path().join("published")).unwrap(), b"x");
        assert!(!dir.path().join("next").exists());
    }
    profile.faults.fail.store(false, Ordering::SeqCst);
    let (state, summary) = profile.run(dir.path());
    assert_eq!(state, RunExecutionState::Succeeded, "{summary}");
    assert!(dir.path().join("next").exists());
    assert_eq!(std::fs::read(dir.path().join("published")).unwrap(), b"x");
    let events = profile.store.1.lock().unwrap();
    let view = factory_runner_api::run_view_from_history("Project", "Test", 1, events.iter());
    assert!(view.facts.storage.is_none());
}

#[test]
fn disk_full_and_unwritable_checkpoint_require_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Arc::new(Profile::default());
    profile.faults.fail.store(true, Ordering::SeqCst);
    profile.faults.checkpoint.store(true, Ordering::SeqCst);
    let (state, summary) = profile.run(dir.path());
    assert_eq!(state, RunExecutionState::Interrupted, "{summary}");
    assert!(summary.contains("Recovery is required"), "{summary}");
    assert!(dir.path().join("published").exists());
    assert!(!dir.path().join("next").exists());
    let journal = profile.store.0.lock().unwrap().last().unwrap().clone();
    assert_eq!(journal.issued().len(), 1);
}

#[test]
fn slow_writes_slow_the_worker_without_pausing() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Arc::new(Profile::default());
    profile.faults.slow.store(true, Ordering::SeqCst);
    let start = Instant::now();
    assert_eq!(profile.run(dir.path()).0, RunExecutionState::Succeeded);
    let count = *profile.faults.seen.lock().unwrap();
    assert!(count >= 4);
    assert!(start.elapsed() >= Duration::from_millis(40 * count as u64));
    assert!(
        profile
            .store
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|j| j.phase() != Phase::Paused)
    );
}

#[test]
fn a_signal_retains_bytes_without_a_successful_seal() {
    use factory_workflows::{output::Stream, run_facts::RunFact};
    let dir = tempfile::tempdir().unwrap();
    let profile = Arc::new(Profile::default());
    let yaml = COMMANDS.replace(
        "printf x >> published; printf ok",
        "printf before; kill -TERM $$",
    );
    let (req, mut launch) = launch_for(dir.path(), &yaml, &profile.store);
    launch.store = profile.clone();
    let events = launch_events(req, launch);
    let result = events
        .iter()
        .find_map(|event| match event {
            RunnerEvent::Recorded { fact } => match &**fact {
                RunFact::OutputV1 { seal } => Some(*seal),
                _ => None,
            },
            _ => None,
        })
        .unwrap();
    assert!(!result.complete);
    assert!(
        profile
            .faults
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.entry == result.entry && c.stream == Stream::Stdout && c.text() == "before")
    );
}
