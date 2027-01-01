//! Fault injection at the actual profile boundary. Displace only the
//! isolated profile's output directory for the duration of a single write.
use factory_storage::JournalStore;
use factory_workflow_runtime::journal::{Journal, Store};
use factory_workflows::output::{Chunk, Failure, Sink, Stream};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Device {
    pub journal: JournalStore,
    pub fault: Arc<Fault>,
}

pub struct Fault {
    pub folder: PathBuf,
    pub stream: Stream,
    pub starts: char,
    pub error: Option<Failure>,
    pub writes: AtomicUsize,
}

impl Store for Device {
    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        self.journal.commit(journal, events)
    }
    fn output(&self, run: &str) -> Option<Arc<dyn Sink>> {
        Some(Arc::new(Writer(
            self.journal.output(run)?,
            self.fault.clone(),
        )))
    }
}

struct Writer(Arc<dyn Sink>, Arc<Fault>);

impl Sink for Writer {
    #[allow(
        clippy::disallowed_methods,
        reason = "measure backpressure against a slow device"
    )]
    fn write(&self, run: &str, part: Chunk) -> Result<(), Failure> {
        let f = &self.1;
        if part.stream == f.stream && part.text().starts_with(f.starts) {
            let n = f.writes.fetch_add(1, Ordering::SeqCst);
            if let Some(reason) = f.error {
                if n == 1 {
                    let dir = f.folder.join("tool-output");
                    let off = f.folder.join("off");
                    fs::rename(&dir, &off).unwrap();
                    fs::write(&dir, b"test").unwrap();
                    let result = self.0.write(run, part);
                    fs::remove_file(&dir).unwrap();
                    fs::rename(off, &dir).unwrap();
                    assert_eq!(result, Err(Failure::Unavailable));
                    return Err(reason);
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        self.0.write(run, part)
    }
    fn retry(&self, run: &str) -> Result<(), Failure> {
        self.0.retry(run)
    }
}
