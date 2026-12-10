//! `terminate_all_children` stops every child in the process, so it gets a test binary of its
//! own rather than running beside the unit tests' children, and its tests take turns.

#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Read},
    os::unix::process::ExitStatusExt,
    sync::{Mutex, MutexGuard, mpsc},
    thread,
    time::Duration,
};

use factory_types::{ChildCommand, PipedChild, TerminatedChildren, terminate_all_children};

/// The most anything that should be prompt may take, generous for a loaded CI machine.
const PROMPTLY: Duration = Duration::from_secs(5);

/// What Bruk's quit gives what it started to exit after `SIGTERM`.
const QUIT_GRACE: Duration = Duration::from_millis(100);

/// A shell step's grace after Stop's `SIGTERM`: longer than the tests wait, so a `SIGKILL` that
/// comes in time came from the quit.
const STEP_GRACE: Duration = Duration::from_secs(60);

/// Held for the whole of a test, so one test's quit doesn't stop another's children.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Starts `/bin/sh` running `script`, and waits for the `ready` line it prints once it is set
/// up, so a signal can't reach it before then.
fn ready_shell(script: &str) -> PipedChild {
    let mut child = ChildCommand::new("/bin/sh")
        .args(["-c", script])
        .spawn_piped()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "ready\n", "{script}");
    child
}

/// A shell step's shell, which starts a process in its group that ignores `SIGTERM`, and waits
/// for it. Returns the shell once that process is there, with that process's pid, and hears that
/// process end: it holds the shell's stdout open, so reading it to the end comes back once the
/// process ends.
fn shell_with_a_process_that_ignores_sigterm() -> (PipedChild, u32, mpsc::Receiver<()>) {
    let mut shell = ChildCommand::new("/bin/sh")
        .args([
            "-c",
            r#"/bin/sh -c 'trap "" TERM; echo $$; exec sleep 30' & wait"#,
        ])
        .grace(STEP_GRACE)
        .spawn_piped()
        .unwrap();
    let mut stdout = BufReader::new(shell.stdout.take().unwrap());
    let mut pid = String::new();
    stdout.read_line(&mut pid).unwrap();
    let stubborn = pid.trim().parse().unwrap();
    let (ended, ends) = mpsc::channel();
    thread::spawn(move || {
        let _ = stdout.read_to_end(&mut Vec::new());
        let _ = ended.send(());
    });
    (shell, stubborn, ends)
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    unsafe { libc::kill(libc::pid_t::try_from(pid).unwrap(), 0) == 0 }
}

#[test]
fn quitting_stops_every_child_and_kills_those_that_ignore_sigterm() {
    let _turn = one_at_a_time();
    assert_eq!(
        terminate_all_children(Duration::from_millis(10)),
        TerminatedChildren::default()
    );

    let polite = ready_shell("echo ready; exec sleep 30");
    let stubborn = ready_shell("trap '' TERM; echo ready; sleep 30");

    let terminated = terminate_all_children(Duration::from_millis(300));
    let mut both = vec![polite.pid(), stubborn.pid()];
    both.sort_unstable();
    assert_eq!(terminated.signalled, both);
    assert_eq!(terminated.still_running, [stubborn.pid()]);
    assert!(terminated.already_stopping.is_empty(), "{terminated:?}");
    assert_eq!(polite.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert_eq!(stubborn.wait().unwrap().signal(), Some(libc::SIGKILL));

    drop((polite, stubborn));
    assert_eq!(
        terminate_all_children(Duration::from_millis(10)),
        TerminatedChildren::default()
    );
}

/// A run's Stop lands just before the quit: the step's shell has died on Stop's `SIGTERM` and
/// the step has let go of it, but the process it started ignores `SIGTERM`. The shell is kept
/// for its `SIGKILL`, and the quit sends it to the whole group.
#[test]
fn quitting_just_after_a_run_stopped_its_step_kills_what_the_step_started() {
    let _turn = one_at_a_time();
    let (shell, stubborn, ends) = shell_with_a_process_that_ignores_sigterm();
    let pid = shell.pid();

    shell.terminate();
    assert_eq!(shell.wait().unwrap().signal(), Some(libc::SIGTERM));
    drop(shell);
    assert!(alive(stubborn), "it ignores SIGTERM");

    let terminated = terminate_all_children(QUIT_GRACE);
    assert_eq!(terminated.signalled, [pid]);
    assert_eq!(terminated.already_stopping, [pid]);
    assert!(terminated.still_running.is_empty(), "{terminated:?}");
    assert!(terminated.reaped.is_empty(), "{terminated:?}");
    ends.recv_timeout(PROMPTLY)
        .expect("the process the stopped step started outlived the quit");
    assert_eq!(
        terminate_all_children(Duration::from_millis(10)),
        TerminatedChildren::default(),
        "the shell wasn't reaped once its group was killed"
    );
}

/// The quit lands before the run's Stop: the quit stops the step's shell and the process it
/// started, and the Stop that follows finds nothing left to do.
#[test]
fn quitting_before_a_run_stops_its_step_kills_what_the_step_started() {
    let _turn = one_at_a_time();
    let (shell, _, ends) = shell_with_a_process_that_ignores_sigterm();
    let pid = shell.pid();

    let terminated = terminate_all_children(QUIT_GRACE);
    assert_eq!(terminated.signalled, [pid]);
    assert!(terminated.already_stopping.is_empty(), "{terminated:?}");
    ends.recv_timeout(PROMPTLY)
        .expect("the process the step started outlived the quit");

    shell.terminate();
    assert_eq!(shell.wait().unwrap().signal(), Some(libc::SIGTERM));
    drop(shell);
    assert_eq!(
        terminate_all_children(Duration::from_millis(10)),
        TerminatedChildren::default()
    );
}
