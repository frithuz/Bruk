//! Serialize complete batches. At most one line can await a write, and
//! HTTP handlers can abandon that wait when the receiver is stopping.
use std::{
    fmt::Display,
    fs::File,
    io::{self, Write},
    os::fd::AsFd,
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Result, anyhow, bail};
use factory_module_api::CancelToken;
use factory_test_support::interrupt;

pub struct Output(Mutex<Writer>);

struct Writer {
    lines: mpsc::SyncSender<String>,
    written: mpsc::Receiver<io::Result<()>>,
}

impl Output {
    pub fn new() -> Result<Self> {
        // A pipe reader may stop forever. Only this thread can block in write.
        // It owns a duplicate without changing the shell's descriptor flags or
        // holding Rust's stdout lock during process teardown.
        let mut stdout = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        let (lines, pending) = mpsc::sync_channel::<String>(1);
        let (report, written) = mpsc::sync_channel(1);
        thread::Builder::new().spawn(move || {
            for line in pending {
                if report.send(stdout.write_all(line.as_bytes())).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self(Mutex::new(Writer { lines, written })))
    }

    pub fn line(&self, message: impl Display, stop: Option<&CancelToken>) -> Result<()> {
        let stopping = || interrupt::cancelled() || stop.is_some_and(CancelToken::is_cancelled);
        let writer = self.0.lock().map_err(|_| anyhow!("output unavailable"))?;
        if stopping() {
            return Ok(());
        }
        writer
            .lines
            .try_send(format!("{message}\n"))
            .map_err(|_| anyhow!("output unavailable"))?;
        while !stopping() {
            match writer.written.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => return Ok(result?),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("output unavailable"),
            }
        }
        Ok(())
    }
}
