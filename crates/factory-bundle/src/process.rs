//! Bound each external tool and reclaim its entire process group before returning.
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use factory_types::{ChildCommand, ChildOutput, kill_process_tree};

pub use factory_test_support::interrupt::{cancelled, listen_for_cancellation};

#[derive(Clone, Copy)]
enum Output {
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

pub(crate) fn build(command: ChildCommand, timeout: Duration, quiet: bool) -> Result<()> {
    // Self-host runs may be recorded by a workflow. Discard both streams
    // as they arrive and expose compiler output only for explicit packaging.
    let output = if quiet {
        Output::Discard
    } else {
        Output::Progress
    };
    let result = supervise(command, timeout, output, &cancelled, |_, _| Ok(()))?;
    ensure!(result.success(), "Dev build failed ({})", result.status);
    Ok(())
}

pub fn capture(
    command: ChildCommand,
    timeout: Duration,
    initialize: impl FnOnce(u32, &mut dyn Write) -> Result<()>,
) -> Result<ChildOutput> {
    supervise(command, timeout, Output::Capture, &cancelled, initialize)
}

fn supervise(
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

pub(crate) fn run(
    command: ChildCommand,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<ChildOutput> {
    let program = command.program().display().to_string();
    supervise(command, timeout, Output::Capture, cancelled, |_, _| Ok(()))
        .with_context(|| format!("running {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::Instant};

    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "only the OS knows when it has reaped orphaned children"
    )]
    fn timeout_stops_the_packaging_shell_and_nested_tools() {
        let temp = tempfile::tempdir().unwrap();
        let shell = ChildCommand::new("bash").current_dir(temp.path()).args([
            "-c",
            r#"
trap '' TERM
echo $$ > shell
bash -c '
  echo $$ > cargo
  sleep 30 &
  echo $! > codesign
  wait
' &
wait
"#,
        ]);
        let error = build(shell, Duration::from_secs(1), true).unwrap_err();
        assert!(error.to_string().contains("still running"), "{error:?}");
        let deadline = Instant::now() + Duration::from_secs(5);
        for name in ["shell", "cargo", "codesign"] {
            let pid = fs::read_to_string(temp.path().join(name))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // SAFETY: signal 0 checks for liveness without sending a signal.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < deadline, "left {name} running");
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        }
    }
}
