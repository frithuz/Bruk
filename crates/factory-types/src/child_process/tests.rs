use std::{
    fs,
    io::{BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use super::*;

/// The most anything that should be prompt may take, generous for a loaded CI machine.
const PROMPTLY: Duration = Duration::from_secs(5);
const SHORT_GRACE: Duration = Duration::from_millis(50);

fn sh(script: &str) -> ChildCommand {
    ChildCommand::new("/bin/sh").arg("-c").arg(script)
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks whether the process exists.
    unsafe { libc::kill(libc::pid_t::try_from(pid).unwrap(), 0) == 0 }
}

/// Whether `pid` is gone within `PROMPTLY`. A process killed with its parent is reaped by init
/// soon after.
#[allow(
    clippy::disallowed_methods,
    reason = "nothing tells a test when a process it didn't start ends, so it polls"
)]
fn gone(pid: u32) -> bool {
    let deadline = Instant::now() + PROMPTLY;
    while alive(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Shell that writes the pid `var` holds to `path` all at once: the line is written next to it
/// and moved into place.
fn write_pid(var: &str, path: &Path) -> String {
    let path = path.display();
    format!("echo {var} > '{path}.tmp' && mv '{path}.tmp' '{path}'")
}

/// Waits for a shell to write a pid to `path` with [`write_pid`]: once the line has ended, it's
/// all there.
#[allow(
    clippy::disallowed_methods,
    reason = "a shell writes the pid, and nothing says when, so the test polls the file"
)]
fn read_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + PROMPTLY;
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && let Some(line) = text.strip_suffix('\n')
            && let Ok(pid) = line.trim().parse()
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", path.display());
        thread::sleep(Duration::from_millis(10));
    }
}

fn first_line(child: &mut PipedChild) -> String {
    let stdout = child.stdout.take().unwrap();
    lossy_lines(BufReader::new(stdout)).next().unwrap().unwrap()
}

fn kill_stray(pid: u32) {
    // SAFETY: plain syscall; the pid is a test's own stray process.
    unsafe {
        libc::kill(libc::pid_t::try_from(pid).unwrap(), libc::SIGKILL);
    }
}

/// `.cargo/config.toml` keeps git in every test, and in everything a test starts (the app's
/// own git calls, agents), off this machine's global and system git config.
#[test]
fn tests_run_git_without_this_machines_global_or_system_config() {
    assert_eq!(
        std::env::var("GIT_CONFIG_GLOBAL").as_deref(),
        Ok("/dev/null")
    );
    assert_eq!(std::env::var("GIT_CONFIG_NOSYSTEM").as_deref(), Ok("1"));

    let dir = tempfile::tempdir().unwrap();
    let output = ChildCommand::new("git")
        .args(["config", "--list", "--show-origin"])
        .current_dir(dir.path())
        // Not even a repository the temporary folder happens to sit in.
        .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
        .run()
        .unwrap();
    assert!(output.success(), "{}", output.stderr_text());
    assert_eq!(
        output.stdout_text(),
        "",
        "git read config from this machine"
    );
}

#[test]
fn run_collects_output_and_the_exit_code() {
    let output = sh("printf out; printf err >&2; exit 3").run().unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(output.stdout, b"out");
    assert_eq!(output.stderr, b"err");
    assert!(!output.output_incomplete);
    assert!(!output.success());
}

#[test]
fn run_decodes_invalid_utf8_lossily() {
    let output = sh(r"printf 'a\377b'").run().unwrap();
    assert_eq!(output.stdout, b"a\xffb");
    assert_eq!(output.stdout_text(), "a\u{fffd}b");
}

#[test]
fn run_writes_stdin_bytes_then_closes_stdin() {
    let output = ChildCommand::new("/bin/cat")
        .stdin_bytes(b"hello".to_vec())
        .run()
        .unwrap();
    assert_eq!(output.stdout, b"hello");
}

#[test]
fn run_without_stdin_bytes_reads_dev_null() {
    let output = ChildCommand::new("/bin/cat").run().unwrap();
    assert!(output.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn a_missing_program_is_not_found() {
    let err = ChildCommand::new("/no/such/program").run().unwrap_err();
    assert!(matches!(err, ChildError::NotFound { .. }), "{err:?}");
}

#[test]
fn a_missing_working_directory_is_a_spawn_error() {
    let err = sh("true").current_dir("/no/such/folder").run().unwrap_err();
    assert!(matches!(err, ChildError::Spawn { .. }), "{err:?}");
    assert!(err.to_string().contains("/no/such/folder"), "{err}");
}

#[test]
fn env_clear_passes_only_what_is_set() {
    let output = ChildCommand::new("/usr/bin/env")
        .env_clear()
        .env("ONLY", "1")
        .run()
        .unwrap();
    assert_eq!(output.stdout_text(), "ONLY=1\n");
}

#[test]
fn removals_apply_to_inherited_variables_and_set_ones_are_kept() {
    assert!(std::env::var_os("HOME").is_some() && std::env::var_os("PATH").is_some());
    let output = ChildCommand::new("/usr/bin/env")
        .env_remove("HOME")
        .env_remove_prefix("pAt")
        .env("PATHLIKE", "kept")
        .run()
        .unwrap();
    let text = output.stdout_text();
    let names: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect();
    assert!(!names.contains(&"HOME"), "{names:?}");
    assert!(!names.contains(&"PATH"), "{names:?}");
    assert!(text.lines().any(|line| line == "PATHLIKE=kept"), "{text}");
}

#[test]
fn removals_match_names_and_prefixes() {
    let command = ChildCommand::new("pnpm")
        .env_remove("NODE_OPTIONS")
        .env_remove_prefix("npm_config_");
    assert!(command.removes_var("NODE_OPTIONS"));
    assert!(!command.removes_var("node_options"));
    assert!(command.removes_var("npm_config_registry"));
    assert!(command.removes_var("NPM_CONFIG_REGISTRY"));
    assert!(!command.removes_var("npm_conf"));
}

#[test]
fn a_timeout_stops_the_whole_group() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleep.pid");
    let armed = CancelToken::new();
    let command = sh(&format!("sleep 30 & {}; wait", write_pid("$!", &pid_file)))
        .timeout(Duration::from_millis(20))
        .grace(SHORT_GRACE)
        .arm_timeout_on(&armed);
    let running = thread::spawn(move || command.run());
    let sleeper = read_pid(&pid_file);
    // Only now that the whole group is there does its time start running out.
    armed.cancel();
    let err = running.join().unwrap().unwrap_err();
    assert!(matches!(err, ChildError::TimedOut { .. }), "{err:?}");
    assert!(gone(sleeper), "the background sleep survived");
}

#[test]
fn cancelling_escalates_to_sigkill_for_a_group_that_ignores_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    let shell_pid = dir.path().join("shell.pid");
    let sleep_pid = dir.path().join("sleep.pid");
    let script = format!(
        "trap '' TERM; {}; sleep 30 & {}; wait",
        write_pid("$$", &shell_pid),
        write_pid("$!", &sleep_pid)
    );
    let ready = sleep_pid.clone();
    let err = sh(&script)
        .grace(SHORT_GRACE)
        .run_cancellable(&|| fs::read_to_string(&ready).is_ok_and(|pid| pid.ends_with('\n')))
        .unwrap_err();
    assert!(matches!(err, ChildError::Cancelled), "{err:?}");
    assert!(gone(read_pid(&shell_pid)), "the shell survived");
    assert!(gone(read_pid(&sleep_pid)), "the background sleep survived");
}

/// Cancels `cancel` once a pid is in `pid_file`, from a thread of its own, which returns the
/// pid.
fn cancel_once_written(cancel: &CancelToken, pid_file: &Path) -> thread::JoinHandle<u32> {
    let cancel = cancel.clone();
    let pid_file = pid_file.to_owned();
    thread::spawn(move || {
        let pid = read_pid(&pid_file);
        cancel.cancel();
        pid
    })
}

#[test]
fn cancelling_the_token_stops_the_running_group_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleep.pid");
    let cancel = CancelToken::new();
    let canceller = cancel_once_written(&cancel, &pid_file);
    // Nothing looks at the token but its wake: were it not to come, the run would last as long
    // as the sleep.
    let err = sh(&format!("sleep 30 & {}; wait", write_pid("$!", &pid_file)))
        .grace(SHORT_GRACE)
        .run_with_cancel(&cancel)
        .unwrap_err();
    assert!(matches!(err, ChildError::Cancelled), "{err:?}");
    assert!(
        gone(canceller.join().unwrap()),
        "the background sleep survived"
    );
}

#[test]
fn cancelling_the_token_stops_what_holds_the_pipes_after_the_child_exits() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleep.pid");
    let cancel = CancelToken::new();
    let canceller = cancel_once_written(&cancel, &pid_file);
    let err = sh(&format!("sleep 30 & {}", write_pid("$!", &pid_file)))
        .grace(SHORT_GRACE)
        .drain_timeout(Duration::from_secs(30))
        .run_with_cancel(&cancel)
        .unwrap_err();
    assert!(matches!(err, ChildError::Cancelled), "{err:?}");
    assert!(
        gone(canceller.join().unwrap()),
        "the background sleep survived"
    );
}

#[test]
fn a_cancelled_token_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let cancel = CancelToken::new();
    cancel.cancel();
    let err = sh(&format!("touch '{}'", marker.display()))
        .run_with_cancel(&cancel)
        .unwrap_err();
    assert!(matches!(err, ChildError::Cancelled), "{err:?}");
    assert!(!marker.exists());
}

#[test]
fn cancelling_wakes_a_wait_for_the_child() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .grace(SHORT_GRACE)
        .spawn_piped()
        .unwrap();
    let cancel = CancelToken::new();
    let _wake = {
        let supervised = Arc::clone(&child.supervised);
        cancel.on_cancel(move || supervised.wake())
    };
    let (waiting, waits) = mpsc::channel();
    child.supervised.on_wait(move || {
        let _ = waiting.send(());
    });
    let canceller = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            // The wait keeps the state locked until it waits, so this cancel lands while it does.
            waits.recv_timeout(PROMPTLY).unwrap();
            cancel.cancel();
        })
    };
    assert!(matches!(
        child.supervised.wait_event(None, Some(&cancel)),
        Waited::Pending
    ));
    canceller.join().unwrap();
}

#[test]
fn cancelling_wakes_a_wait_for_the_pipes_to_close() {
    let mut holder = Command::new("/bin/sleep")
        .arg("30")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let collector = Collector::start(holder.stdout.take(), holder.stderr.take(), None);
    let cancel = CancelToken::new();
    let _wake = {
        let collected = Arc::clone(&collector.shared);
        cancel.on_cancel(move || Collector::wake(&collected))
    };
    let (waiting, waits) = mpsc::channel();
    lock(&collector.shared.0).on_wait = Some(Box::new(move || {
        let _ = waiting.send(());
    }));
    let canceller = {
        let cancel = cancel.clone();
        thread::spawn(move || {
            waits.recv_timeout(PROMPTLY).unwrap();
            cancel.cancel();
        })
    };
    assert!(!collector.wait_closed(None, Some(&cancel)));
    canceller.join().unwrap();
    holder.kill().unwrap();
    holder.wait().unwrap();
}

#[test]
fn run_returns_when_a_background_process_holds_the_pipes() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleep.pid");
    // Long enough for "done" to be read on a busy machine: the pipes are read only this long.
    let output = sh(&format!(
        "sleep 30 & {}; echo done",
        write_pid("$!", &pid_file)
    ))
    .drain_timeout(Duration::from_millis(200))
    .run()
    .unwrap();
    assert!(output.success());
    assert_eq!(output.stdout, b"done\n");
    assert!(output.output_incomplete);
    let stray = read_pid(&pid_file);
    assert!(
        alive(stray),
        "a process left running after a normal exit is left alone"
    );
    kill_stray(stray);
}

#[test]
fn a_piped_child_talks_over_its_pipes() {
    let mut child = ChildCommand::new("/bin/cat").spawn_piped().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"hello\n").unwrap();
    drop(stdin);
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    assert_eq!(stdout, "hello\n");
    assert!(child.wait().unwrap().success());
}

#[test]
fn exit_codes_and_signals_are_reported() {
    for (script, code, signal) in [
        ("exit 0", Some(0), None),
        ("exit 7", Some(7), None),
        ("exit 255", Some(255), None),
        ("kill -9 $$", None, Some(libc::SIGKILL)),
    ] {
        let child = sh(script).spawn_piped().unwrap();
        let status = child.wait().unwrap();
        assert_eq!((status.code(), status.signal()), (code, signal), "{script}");
    }
}

#[test]
fn an_exited_child_stays_unreaped_until_it_is_dropped() {
    let child = sh("exit 4").spawn_piped().unwrap();
    let pid = child.pid();
    assert_eq!(child.wait().unwrap().code(), Some(4));
    assert!(alive(pid), "reaped before the handle was dropped");
    assert_eq!(
        child.try_wait().unwrap().and_then(|status| status.code()),
        Some(4)
    );
    drop(child);
    assert!(gone(pid));
}

#[test]
fn terminate_stops_the_group_of_a_piped_child() {
    let mut child = sh("sleep 30 & echo $!; wait").spawn_piped().unwrap();
    let sleep_pid: u32 = first_line(&mut child).parse().unwrap();
    child.terminate();
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert!(gone(sleep_pid));
}

#[test]
fn terminate_after_exit_still_stops_what_the_child_left_running() {
    let mut child = sh("sleep 30 & echo $!").spawn_piped().unwrap();
    let sleep_pid: u32 = first_line(&mut child).parse().unwrap();
    assert!(child.wait().unwrap().success());
    assert!(alive(sleep_pid));
    child.terminate();
    assert!(gone(sleep_pid));
}

#[test]
fn dropping_a_running_piped_child_stops_it() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .grace(SHORT_GRACE)
        .spawn_piped()
        .unwrap();
    let pid = child.pid();
    drop(child);
    assert!(gone(pid));
}

#[test]
fn a_terminator_stops_the_child_from_another_thread() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .spawn_piped()
        .unwrap();
    let terminator = child.terminator();
    assert_eq!(terminator.pid(), child.pid());
    let (waiting, waits) = mpsc::channel();
    child.supervised.on_wait(move || {
        let _ = waiting.send(());
    });
    let stopper = thread::spawn(move || {
        // The wait keeps the state locked until it waits, so this lands while `wait` blocks.
        waits.recv_timeout(PROMPTLY).unwrap();
        terminator.terminate();
    });
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    stopper.join().unwrap();
}

#[test]
fn a_piped_child_is_stopped_at_its_timeout() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .timeout(Duration::from_millis(20))
        .spawn_piped()
        .unwrap();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(child.timed_out());
}

#[test]
fn a_running_piped_child_has_no_status_yet() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .grace(SHORT_GRACE)
        .spawn_piped()
        .unwrap();
    assert!(child.wait_timeout(Duration::ZERO).unwrap().is_none());
    assert!(child.try_wait().unwrap().is_none());
    assert!(!child.timed_out());
}

#[test]
fn terminate_process_tree_signals_a_child_that_leads_no_group() {
    let mut child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
    terminate_process_tree(child.id());
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
}

#[test]
fn process_tree_signals_reach_a_whole_group() {
    use std::os::unix::process::CommandExt;

    let mut child = Command::new("/bin/sh")
        .args(["-c", "trap '' TERM; sleep 30 & echo $!; wait"])
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let sleep_pid: u32 = lossy_lines(BufReader::new(child.stdout.take().unwrap()))
        .next()
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    terminate_process_tree(child.id());
    assert_eq!(child.try_wait().unwrap(), None, "SIGTERM is ignored");
    kill_process_tree(child.id());
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    assert!(gone(sleep_pid));
}

fn fake_shell(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("fake-shell");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// `query_login_shell_path`, retrying while another test's fork still holds the fresh script
/// open for writing (`ETXTBSY`).
#[allow(
    clippy::disallowed_methods,
    reason = "nothing says when another test's fork lets the script go, so it tries again after a while"
)]
fn query(shell: &Path, timeout: Duration) -> Result<Vec<PathBuf>, LoginShellPathError> {
    let mut tries = 0;
    loop {
        let result = query_login_shell_path(shell, timeout);
        match &result {
            Err(err) if err.reason.contains("busy") && tries < 20 => {
                tries += 1;
                thread::sleep(Duration::from_millis(50));
            }
            _ => return result,
        }
    }
}

#[test]
fn the_login_shell_path_is_read_past_startup_noise() {
    let dir = tempfile::tempdir().unwrap();
    let shell = fake_shell(
        dir.path(),
        r#"echo "Last login: today"
echo "startup warning" >&2
[ "$1 $2 $3" = "-l -i -c" ] || exit 64
[ "$BRUK_RESOLVING_ENVIRONMENT" = 1 ] || exit 65
PATH="/opt/fake/bin::/usr/bin:/bin"
export PATH
/bin/sh -c "$4"
echo "logout noise""#,
    );
    assert_eq!(
        query(&shell, PROMPTLY).unwrap(),
        [
            PathBuf::from("/opt/fake/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin")
        ]
    );
}

#[test]
fn a_login_shell_that_hangs_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let shell = fake_shell(dir.path(), "exec /bin/sleep 30");
    let err = query(&shell, Duration::from_millis(50)).unwrap_err();
    assert!(err.reason.contains("didn't finish"), "{err}");
}

#[test]
fn a_login_shell_that_prints_no_path_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let shell = fake_shell(dir.path(), "echo 'not a shell' >&2; exit 2");
    let err = query(&shell, PROMPTLY).unwrap_err();
    assert!(err.reason.contains("not a shell"), "{err}");
}

#[test]
fn a_child_started_in_a_new_session_leads_it() {
    let child = ChildCommand::new("/bin/sleep")
        .arg("30")
        .new_session()
        .spawn_piped()
        .unwrap();
    let pid = libc::pid_t::try_from(child.pid()).unwrap();
    // SAFETY: plain syscalls on our own child, which hasn't been reaped.
    let (session, group) = unsafe { (libc::getsid(pid), libc::getpgid(pid)) };
    assert_eq!(
        session, pid,
        "a session of its own leaves it without a controlling terminal"
    );
    assert_eq!(group, pid);
}

/// A leader that dies on `SIGTERM` stays unreaped until the `SIGKILL` that follows is sent, even
/// once its handle is dropped, so what in its group ignored `SIGTERM` is still killed. The
/// `SIGKILL` is held back until the handle has been dropped.
#[test]
fn the_group_is_still_killed_when_its_leader_died_on_sigterm_and_was_dropped() {
    let mut child = sh(r#"/bin/sh -c 'trap "" TERM; echo $$; exec sleep 30' & wait"#)
        .grace(Duration::ZERO)
        .spawn_piped()
        .unwrap();
    let leader = child.pid();
    let stubborn: u32 = first_line(&mut child).parse().unwrap();
    let supervised = Arc::clone(&child.supervised);
    supervised.hold_kill();
    child.terminate();
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(alive(stubborn), "it ignores SIGTERM");
    drop(child);
    assert!(
        alive(leader),
        "the leader was reaped before the SIGKILL was sent"
    );
    supervised.release_kill();
    assert!(gone(stubborn), "the process that ignored SIGTERM survived");
    assert!(
        gone(leader),
        "the leader wasn't reaped once the SIGKILL was sent"
    );
}

#[test]
fn the_shell_retains_its_attempt_lock_after_the_launcher_drops_it() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("worker.lock");
    let lease = fs::File::create(&path).unwrap();
    lease.try_lock().unwrap();
    let mut child = sh("printf ready; read answer")
        .new_session()
        .inherit_lease(lease)
        .spawn_piped()
        .unwrap();
    let mut ready = [0; 5];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(&ready, b"ready");
    let other = fs::File::open(&path).unwrap();
    assert!(matches!(
        other.try_lock(),
        Err(fs::TryLockError::WouldBlock)
    ));
    writeln!(child.stdin.as_mut().unwrap(), "exit").unwrap();
    assert!(child.wait_timeout(PROMPTLY).unwrap().unwrap().success());
    other.try_lock().unwrap();
}

#[test]
fn a_slow_receiver_does_not_spend_the_drain_budget() {
    let (started, observed) = mpsc::channel();
    let (release, slow) = mpsc::channel();
    let slow = Mutex::new(slow);
    let run = thread::spawn(move || {
        sh("printf 'hello'; printf 'world' >&2")
            .drain_timeout(Duration::from_millis(100))
            .on_output(move |source, bytes| {
                started.send((source, bytes.to_vec())).unwrap();
                slow.lock().unwrap().recv_timeout(PROMPTLY).unwrap();
            })
            .run()
            .unwrap()
    });
    let a = observed.recv_timeout(PROMPTLY).unwrap();
    let b = observed.recv_timeout(PROMPTLY).unwrap();
    assert_ne!(a.0, b.0);
    // The child has already exited. Keep both readers in their callbacks
    // past the ordinary deadline while checking for additional writes.
    assert!(matches!(
        observed.recv_timeout(Duration::from_millis(250)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    release.send(()).unwrap();
    release.send(()).unwrap();
    let out = run.join().unwrap();
    assert!(!out.output_incomplete);
    for (source, bytes) in [a, b] {
        assert_eq!(
            bytes,
            match source {
                Pipe::Stdout => &out.stdout,
                Pipe::Stderr => &out.stderr,
            }
            .as_slice()
        );
    }
}

#[test]
fn cancellation_during_drain_keeps_received_bytes_and_releases_the_receiver() {
    let (send, recv) = mpsc::channel();
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let run = thread::spawn(move || {
        sh("sleep 20 & echo $!")
            .drain_timeout(Duration::from_secs(15))
            .on_output(move |source, bytes| send.send((source, bytes.to_vec())).unwrap())
            .run_with_cancel(&stop)
    });
    let (pipe, pid) = recv.recv_timeout(PROMPTLY).unwrap();
    assert_eq!(pipe, Pipe::Stdout);
    let pid = String::from_utf8(pid).unwrap().trim().parse().unwrap();
    cancel.cancel();
    assert!(matches!(run.join().unwrap(), Err(ChildError::Cancelled)));
    if alive(pid) {
        kill_stray(pid)
    }
    assert!(matches!(
        recv.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}
