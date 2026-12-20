//! Shared ownership of listeners, accepted sockets, and worker lifetimes.
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{Result, anyhow, bail, ensure};
use factory_module_api::CancelToken;

const MAX_ACTIVE: usize = 32;
const MAX_CONNECTIONS: usize = 4096;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Limits {
    Peers(usize),
    Capture,
    // A walkthrough retains no traffic and only limits concurrent clients.
    Walkthrough,
}

#[derive(Default)]
pub(crate) struct Budget(AtomicUsize);

impl Budget {
    pub fn charge(&self, bytes: usize) -> Result<()> {
        ensure!(
            self.0.fetch_add(bytes, Ordering::Relaxed) + bytes <= MAX_BYTES,
            "loopback capture limit exceeded"
        );
        Ok(())
    }
}

pub(crate) struct Server {
    cancel: CancelToken,
    drain: CancelToken,
    finite: bool,
    worker: Option<JoinHandle<Result<()>>>,
    done: mpsc::Receiver<()>,
}

fn join(worker: JoinHandle<Result<()>>) -> Result<()> {
    worker
        .join()
        .map_err(|_| anyhow!("loopback worker panicked"))?
}

impl Server {
    /// A finite peer accepts exactly the requested number of connections.
    /// An HTTP receiver keeps listening until its owner stops it.
    pub fn listen(
        port: u16,
        limits: Limits,
        serve: impl Fn(TcpStream, usize, &CancelToken) -> Result<()> + Send + Sync + 'static,
    ) -> Result<(SocketAddr, Self)> {
        let expected = if let Limits::Peers(n) = limits {
            ensure!(
                (1..=MAX_CONNECTIONS).contains(&n),
                "invalid connection count"
            );
            Some(n)
        } else {
            None
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let cancel = CancelToken::new();
        let drain = CancelToken::new();
        let closing = drain.clone();
        let stop = cancel.clone();
        let serve = Arc::new(serve);
        let (signal, done) = mpsc::channel();
        let worker = thread::Builder::new().spawn(move || {
            let mut workers = Vec::<JoinHandle<Result<()>>>::new();
            let mut accepted = 0;
            // Report before cancelling. A sibling can return a cancellation
            // error first in join order, even when it did not cause the failure.
            let (errors, first) = mpsc::sync_channel(1);
            let cancel_all = stop.clone();
            let fail = move |error| {
                let _ = errors.try_send(error);
                cancel_all.cancel();
            };
            let result = (|| -> Result<()> {
                while !stop.is_cancelled() && Some(accepted) != expected {
                    while let Some(index) = workers.iter().position(JoinHandle::is_finished) {
                        join(workers.swap_remove(index))?;
                    }
                    // Check before accept so a concurrent finish cannot skip a
                    // connection queued just after an empty accept.
                    let draining = closing.is_cancelled();
                    let (stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            if draining {
                                break;
                            }
                            closing.wait_timeout(Duration::from_millis(5));
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    };
                    if matches!(limits, Limits::Walkthrough) {
                        if workers.len() >= MAX_ACTIVE {
                            continue;
                        }
                    } else {
                        ensure!(
                            workers.len() < MAX_ACTIVE && accepted < MAX_CONNECTIONS,
                            "loopback connection limit exceeded"
                        );
                    }
                    // macOS also applies the listener's nonblocking flag to accepted sockets.
                    stream.set_nonblocking(false)?;
                    stream.set_nodelay(true)?;
                    let socket = stream.try_clone()?;
                    let token = stop.clone();
                    let handler = serve.clone();
                    let fail = fail.clone();
                    workers.push(thread::Builder::new().spawn(move || {
                        let _close = token.on_cancel(move || {
                            let _ = socket.shutdown(Shutdown::Both);
                        });
                        if let Err(error) = handler(stream, accepted, &token) {
                            fail(error);
                        }
                        Ok(())
                    })?);
                    accepted += 1;
                }
                Ok(())
            })();
            drop(listener);
            if let Err(error) = result {
                fail(error);
            }
            for worker in workers {
                if let Err(error) = join(worker) {
                    fail(error);
                }
            }
            let _ = signal.send(());
            if let Ok(error) = first.try_recv() {
                return Err(error);
            }
            if expected.is_some_and(|n| n != accepted) {
                bail!("SDK peer stopped after {accepted} connections");
            }
            Ok(())
        })?;
        Ok((
            addr,
            Self {
                cancel,
                drain,
                finite: expected.is_some(),
                worker: Some(worker),
                done,
            },
        ))
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
        self.drain.cancel();
    }

    pub fn wait_until(&mut self, stopping: impl Fn() -> bool) -> Result<()> {
        while !stopping() && !self.cancel.wait_timeout(Duration::from_millis(50)) {}
        self.finish(Duration::ZERO)
    }

    pub fn finish(&mut self, grace: Duration) -> Result<()> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        if !self.finite {
            self.drain.cancel();
        }
        if grace.is_zero() || self.done.recv_timeout(grace).is_err() {
            self.cancel();
        }
        join(worker)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.finish(Duration::ZERO);
    }
}
