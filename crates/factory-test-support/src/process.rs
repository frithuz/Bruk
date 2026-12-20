//! Bound each external tool and reclaim its entire process group before returning.
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use factory_types::{ChildCommand, ChildOutput, kill_process_tree};

use crate::interrupt::cancelled;

#[derive(Clone, Copy)]
pub enum Output {
    Capture,
    Progress,
    Discard,
}

fn drain(
    mut stream: impl Read + Send + 'static,
    output: Output,
) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = match output {
            Output::Capture => io::copy(&mut stream, &mut bytes),
            Output::Progress => io::copy(&mut stream, &mut io::stderr()),
            Output::Discard => io::copy(&mut stream, &mut io::sink()),
        }
        .map(|_| bytes);
        let _ = send.send(result);
    });
    recv
}

pub fn capture(
    command: ChildCommand,
    timeout: Duration,
    initialize: impl FnOnce(u32, &mut dyn Write) -> Result<()>,
) -> Result<ChildOutput> {
    supervise(command, timeout, Output::Capture, &cancelled, initialize)
}

pub fn supervise(
    command: ChildCommand,
    timeout: Duration,
    output: Output,
    cancelled: &dyn Fn() -> bool,
    initialize: impl FnOnce(u32, &mut dyn Write) -> Result<()>,
) -> Result<ChildOutput> {
    ensure!(!cancelled(), "cancelled");
    let mut child = command
        .timeout(timeout)
        .grace(Duration::ZERO)
        .spawn_piped()?;
    let stdout = drain(child.stdout.take().unwrap(), output);
    let stderr = drain(child.stderr.take().unwrap(), output);
    let outcome = (|| -> Result<_> {
        let mut stdin = child.stdin.take().unwrap();
        initialize(child.pid(), &mut stdin)?;
        drop(stdin);
        loop {
            ensure!(!cancelled(), "cancelled");
            ensure!(!child.timed_out(), "child timed out");
            if let Some(status) = child.wait_timeout(Duration::from_millis(20))? {
                return Ok(status);
            }
        }
    })();
    // The leader stays unreaped while we signal the group, even when a
    // descendant holds a pipe open after the command itself has exited.
    kill_process_tree(child.pid());
    child
        .wait_timeout(Duration::from_secs(2))?
        .context("could not stop child")?;
    ensure!(!cancelled(), "cancelled");
    ensure!(
        !child.timed_out(),
        "child was still running after {}s",
        timeout.as_secs_f64()
    );
    Ok(ChildOutput {
        status: outcome?,
        stdout: stdout.recv_timeout(Duration::from_secs(1))??,
        stderr: stderr.recv_timeout(Duration::from_secs(1))??,
        output_incomplete: false,
    })
}
