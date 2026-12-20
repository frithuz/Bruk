//! Each desktop connection gets a separate, isolated SDK process. Only protocol
//! frames cross the socket. The verifier never shares handles with either peer.
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    path::Path,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use factory_module_api::CancelToken;
use factory_module_protocol::MAX_FRAME;
use factory_types::{ChildCommand, kill_process_tree};
use serde_json::Value;

use crate::server::{Budget, Limits, Server};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Direction {
    ToSdk,
    FromSdk,
}

pub struct Frame {
    /// Zero-based accept order, independent of child scheduling.
    pub connection: usize,
    pub direction: Direction,
    /// Original bytes including the terminating newline.
    pub bytes: Vec<u8>,
}

impl Frame {
    pub fn json(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&self.bytes)?)
    }
}

struct Capture {
    budget: Budget,
    frames: mpsc::Sender<Arc<Frame>>,
}

impl Capture {
    fn forward(
        &self,
        connection: usize,
        direction: Direction,
        input: impl Read,
        mut output: impl Write,
    ) -> Result<()> {
        let mut reader = BufReader::new(input);
        loop {
            let mut bytes = Vec::new();
            let count = reader
                .by_ref()
                .take(MAX_FRAME as u64 + 1)
                .read_until(b'\n', &mut bytes)?;
            if count == 0 {
                return Ok(());
            }
            ensure!(bytes.ends_with(b"\n"), "incomplete or oversized SDK frame");
            self.budget.charge(count + size_of::<Frame>())?;
            let frame = Arc::new(Frame {
                connection,
                direction,
                bytes,
            });
            ensure!(frame.json()?.is_object(), "invalid SDK frame");
            self.frames
                .send(frame.clone())
                .map_err(|_| anyhow::anyhow!("frame receiver closed"))?;
            output.write_all(&frame.bytes)?;
            output.flush()?;
        }
    }

    fn serve(
        &self,
        stream: TcpStream,
        id: usize,
        token: &CancelToken,
        binary: &Path,
        home: &Path,
        timeout: Duration,
    ) -> Result<()> {
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let mut child = ChildCommand::new(binary)
            .env_clear()
            .env("HOME", home)
            .current_dir(home)
            .new_session()
            .timeout(timeout)
            .grace(Duration::ZERO)
            .spawn_piped()?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let stop = child.terminator();
        let _stop = token.on_cancel(move || stop.terminate());
        thread::scope(|scope| {
            let input = scope.spawn(|| {
                let result = self.forward(id, Direction::ToSdk, &stream, stdin);
                if result.is_err() {
                    child.terminate();
                }
                result
            });
            let output = scope.spawn(|| {
                let result = self.forward(id, Direction::FromSdk, stdout, &stream);
                if result.is_err() {
                    child.terminate();
                }
                result
            });
            // Do not forward possibly sensitive SDK diagnostics to the desktop.
            scope.spawn(|| io::copy(&mut stderr, &mut io::sink()));
            let status = child.wait();
            // Hold the leader unreaped until its helpers have closed inherited pipes.
            kill_process_tree(child.pid());
            let _ = stream.shutdown(Shutdown::Read);
            let incoming = input.join().expect("SDK input worker panicked");
            let outgoing = output.join().expect("SDK output worker panicked");
            ensure!(!token.is_cancelled(), "SDK connection {id} cancelled");
            ensure!(!child.timed_out(), "SDK connection {id} timed out");
            incoming.with_context(|| {
                format!("SDK connection {id} failed forwarding a frame to the SDK")
            })?;
            outgoing.with_context(|| {
                format!("SDK connection {id} failed forwarding a frame from the SDK")
            })?;
            let status = status?;
            ensure!(status.success(), "SDK connection {id} failed with {status}");
            Ok(())
        })
    }
}

pub struct SdkBridge {
    pub address: SocketAddr,
    server: Server,
    frames: mpsc::Receiver<Arc<Frame>>,
}

impl SdkBridge {
    /// Use a workspace separate from the application's private home.
    pub fn start(
        binary: &Path,
        home: &Path,
        connections: usize,
        timeout: Duration,
    ) -> Result<Self> {
        ensure!(!timeout.is_zero(), "missing SDK timeout");
        let binary = fs::canonicalize(binary)?;
        let home = fs::canonicalize(home)?;
        let (tx, frames) = mpsc::channel();
        let capture = Capture {
            budget: Budget::default(),
            frames: tx,
        };
        let (address, server) =
            Server::listen(0, Limits::Peers(connections), move |stream, id, token| {
                capture.serve(stream, id, token, &binary, &home, timeout)
            })?;
        Ok(Self {
            address,
            server,
            frames,
        })
    }

    pub fn cancel(&self) {
        self.server.cancel();
    }

    /// After the desktop exits, allow final frames to drain, then stop any
    /// outstanding workers. A missing connection or failed SDK is an error.
    pub fn finish(mut self) -> Result<Vec<Arc<Frame>>> {
        self.server.finish(Duration::from_secs(3))?;
        Ok(self.frames.try_iter().collect())
    }
}
