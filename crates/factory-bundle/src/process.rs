//! Package and inspect the Dev app using the shared process supervisor.
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use factory_test_support::process::{Output, supervise};
use factory_types::{ChildCommand, ChildOutput};

pub use factory_test_support::{
    interrupt::{cancelled, listen_for_cancellation},
    process::capture,
};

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
    use std::{fs, io, thread, time::Instant};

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
