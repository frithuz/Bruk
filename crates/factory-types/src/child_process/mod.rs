//! One way to start child processes, so they all get the same lifecycle.
//!
//! - **Process groups.** Every child leads a process group of its own, and stopping it signals
//!   the whole group, so helpers it started (an agent's MCP servers, a shell step's pipeline)
//!   stop with it.
//! - **`SIGTERM`, then `SIGKILL`.** Stopping sends `SIGTERM`, then `SIGKILL` once
//!   [`ChildCommand::grace`] has passed. A child that has exited is kept unreaped until its
//!   owner is done with it and any `SIGKILL` that is due has been sent, so a signal never
//!   reaches a group that has since been given the same id.
//! - **Deadlines and cancellation.** [`ChildCommand::timeout`] stops the group when it passes;
//!   [`ChildCommand::run_with_cancel`] stops it the moment the caller's [`CancelToken`] is
//!   cancelled.
//! - **Bounded pipe draining.** [`ChildCommand::run`] reads stdout and stderr on their own
//!   threads, and stops waiting for them [`ChildCommand::drain_timeout`] after the child exits,
//!   so a background process that holds the pipes open can't hang the caller.
//! - **Lossy decoding.** [`ChildOutput::stdout_text`] and [`lossy_lines`] replace invalid UTF-8
//!   rather than failing on it.
//! - **App-quit cleanup.** [`terminate_all_children`] stops every child that is still running.
//!
//! [`ChildCommand::spawn_piped`] hands the caller the child's pipes for talking to it, such as an
//! agent over JSON-RPC, with the same lifecycle. [`login_shell_path`] gives the user's login-shell
//! `PATH`, which an app started from Finder doesn't inherit, and [`CommandPath`] says whether a
//! project's commands get it.

mod command_path;
mod lines;
mod login_shell;
mod supervisor;
mod sys;

#[cfg(all(test, unix))]
mod tests;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt, io,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{CancelToken, services::diagnostic_id};

pub use command_path::{CommandPath, ResolvedCommandPath, bruk_path};
pub use lines::{LossyLines, lossy_lines};
pub use login_shell::{
    LOGIN_SHELL_TIMEOUT, LoginShellPathError, RESOLVING_ENVIRONMENT_VAR, login_shell_path,
    query_login_shell_path, refresh_login_shell_path, user_login_shell,
};
pub use supervisor::{TerminatedChildren, terminate_all_children};

use supervisor::{Supervised, Waited};
use sys::Signal;

/// How long a child gets to exit after `SIGTERM` before it is sent `SIGKILL`.
pub const DEFAULT_GRACE: Duration = Duration::from_secs(2);

/// How long [`ChildCommand::run`] waits for the pipes to close after the child exits.
pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

/// How often [`ChildCommand::run_cancellable`] asks whether it has been cancelled.
/// [`ChildCommand::run_with_cancel`] doesn't ask: its token wakes it.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// Sends `SIGTERM` to `pid` and, when it leads a process group, to everything in that group.
///
/// For code that only kept a child's pid. It sends the one signal: nothing follows up with
/// `SIGKILL`, which children started with [`ChildCommand`] get from [`ChildTerminator`]. Only
/// pass the pid of a child that hasn't been reaped yet; once it has, the pid can belong to
/// another process. On Windows it runs `taskkill /T`.
pub fn terminate_process_tree(pid: u32) {
    sys::signal_tree(pid, Signal::Terminate);
}

/// Sends `SIGKILL` to `pid` and, when it leads a process group, to everything in that group.
/// The same caveats as [`terminate_process_tree`] apply. On Windows it runs `taskkill /T /F`.
pub fn kill_process_tree(pid: u32) {
    sys::signal_tree(pid, Signal::Kill);
}

/// A child process to start: the program, its arguments and environment, and the limits it runs
/// under.
///
/// The environment is Bruk's own unless [`ChildCommand::env_clear`] is used, minus what
/// [`ChildCommand::env_remove`] and [`ChildCommand::env_remove_prefix`] remove, plus what
/// [`ChildCommand::env`] sets. Removals apply to the inherited environment only, so a variable
/// set with `env` is always passed. A bare program name is looked up on the child's `PATH`.
#[derive(Clone)]
#[must_use = "a ChildCommand does nothing until it is run"]
pub struct ChildCommand {
    program: PathBuf,
    args: Vec<OsString>,
    current_dir: Option<PathBuf>,
    env: BTreeMap<OsString, OsString>,
    env_clear: bool,
    env_remove: BTreeSet<OsString>,
    env_remove_prefixes: Vec<String>,
    tap: Option<Tap>,
    stdin_bytes: Option<Vec<u8>>,
    timeout: Option<Duration>,
    grace: Duration,
    drain_timeout: Duration,
    new_session: bool,
    #[cfg(unix)]
    lease: Option<Arc<std::fs::File>>,
    /// Counts [`ChildCommand::timeout`] from when this is cancelled rather than from the start:
    /// [`ChildCommand::arm_timeout_on`].
    #[cfg(any(test, feature = "testing"))]
    timeout_armed_by: Option<CancelToken>,
}

impl ChildCommand {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            current_dir: None,
            env: BTreeMap::new(),
            env_clear: false,
            env_remove: BTreeSet::new(),
            env_remove_prefixes: Vec::new(),
            tap: None,
            stdin_bytes: None,
            timeout: None,
            grace: DEFAULT_GRACE,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            new_session: false,
            #[cfg(unix)]
            lease: None,
            #[cfg(any(test, feature = "testing"))]
            timeout_armed_by: None,
        }
    }

    /// Observe reads before any decoding. Runs on the pipe readers and can
    /// slow the producer. The callbacks for different pipes can overlap.
    /// They have all finished when run returns, even on cancellation.
    pub fn on_output(mut self, tap: impl Fn(Pipe, &[u8]) + Send + Sync + 'static) -> Self {
        self.tap = Some(Arc::new(tap));
        self
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.current_dir = Some(dir.into());
        self
    }

    /// Sets a variable. It is passed even if a removal matches it.
    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    /// Sets several variables, as [`ChildCommand::env`] does.
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        self.env.extend(
            vars.into_iter()
                .map(|(name, value)| (name.into(), value.into())),
        );
        self
    }

    /// Starts from an empty environment instead of Bruk's.
    pub fn env_clear(mut self) -> Self {
        self.env_clear = true;
        self
    }

    /// Doesn't pass the inherited variable `name`.
    pub fn env_remove(mut self, name: impl Into<OsString>) -> Self {
        self.env_remove.insert(name.into());
        self
    }

    /// Doesn't pass inherited variables whose names start with `prefix`, ignoring ASCII case, so
    /// `npm_config_` also removes `NPM_CONFIG_REGISTRY`.
    pub fn env_remove_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.env_remove_prefixes.push(prefix.into());
        self
    }

    /// Bytes [`ChildCommand::run`] writes to the child's stdin before closing it. Without them
    /// the child's stdin is `/dev/null`.
    pub fn stdin_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin_bytes = Some(bytes.into());
        self
    }

    /// Stops the child's process group this long after it starts.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// How long the child gets to exit after `SIGTERM` before `SIGKILL`; [`DEFAULT_GRACE`]
    /// unless set.
    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// How long [`ChildCommand::run`] waits for stdout and stderr to close once the child has
    /// exited; [`DEFAULT_DRAIN_TIMEOUT`] unless set.
    pub fn drain_timeout(mut self, drain_timeout: Duration) -> Self {
        self.drain_timeout = drain_timeout;
        self
    }

    /// Starts the child in a new session (`setsid`) rather than just a new process group, so it
    /// has no controlling terminal: when Bruk runs from a terminal, a child that would open
    /// `/dev/tty` to prompt, or an interactive shell that takes over the terminal, can't stop
    /// waiting on it. Unix only; ignored elsewhere.
    pub fn new_session(mut self) -> Self {
        self.new_session = true;
        self
    }

    /// Keep the lock on this file until this child and its inheriting
    /// descendants exit, even if the process that launched them crashes.
    #[cfg(unix)]
    pub fn inherit_lease(mut self, lease: std::fs::File) -> Self {
        self.lease = Some(Arc::new(lease));
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Whether [`ChildCommand::env_remove`] or [`ChildCommand::env_remove_prefix`] remove the
    /// inherited variable `name`.
    pub fn removes_var(&self, name: impl AsRef<OsStr>) -> bool {
        let name = name.as_ref();
        if self.env_remove.contains(name) {
            return true;
        }
        let name = name.as_encoded_bytes();
        self.env_remove_prefixes.iter().any(|prefix| {
            name.len() >= prefix.len()
                && name[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        })
    }

    /// For tests: counts [`ChildCommand::timeout`] from when `armed` is cancelled rather than
    /// from the start, so a test can let the child get ready before its time starts running out.
    #[cfg(any(test, feature = "testing"))]
    pub fn arm_timeout_on(mut self, armed: &CancelToken) -> Self {
        self.timeout_armed_by = Some(armed.clone());
        self
    }

    /// Runs the child to completion and collects its output.
    pub fn run(&self) -> Result<ChildOutput, ChildError> {
        self.run_inner(Cancel::Never)
    }

    /// Runs the child to completion and collects its output, stopping its process group the
    /// moment `cancel` is cancelled, whether the child is still running or has exited and its
    /// output is still being read. Nothing starts if it already is.
    pub fn run_with_cancel(&self, cancel: &CancelToken) -> Result<ChildOutput, ChildError> {
        self.run_inner(Cancel::Token(cancel))
    }

    /// Runs the child to completion and collects its output, stopping its process group as soon
    /// as `cancelled` returns `true`, which is checked every few milliseconds. Prefer
    /// [`ChildCommand::run_with_cancel`], which needs no checking, when there's a token to cancel.
    pub fn run_cancellable(&self, cancelled: &dyn Fn() -> bool) -> Result<ChildOutput, ChildError> {
        self.run_inner(Cancel::Polled(cancelled))
    }

    /// Starts the child with piped stdin, stdout and stderr, for talking to it.
    ///
    /// The returned [`PipedChild`] holds the pipes. Read stdout and stderr on threads of their
    /// own: a child blocks once a pipe it writes to is full. [`ChildCommand::timeout`] applies,
    /// and dropping the handle stops the child if it is still running.
    pub fn spawn_piped(&self) -> Result<PipedChild, ChildError> {
        self.start(Stdio::piped(), None)
    }

    /// Like [`Self::spawn_piped`], reporting the pid, exit and timeout flag once on the
    /// waiter thread. This also covers a handle dropped without waiting for its child.
    pub fn spawn_piped_with_exit(
        &self,
        report: impl FnOnce(u32, io::Result<ExitStatus>, bool) + Send + 'static,
    ) -> Result<PipedChild, ChildError> {
        self.start(Stdio::piped(), Some(Box::new(report)))
    }

    fn run_inner(&self, cancel: Cancel<'_>) -> Result<ChildOutput, ChildError> {
        if cancel.is_cancelled() {
            return Err(ChildError::Cancelled);
        }
        let stdin = if self.stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        };
        let mut child = self.start(stdin, None)?;
        if let (Some(bytes), Some(mut stdin)) = (self.stdin_bytes.clone(), child.stdin.take()) {
            thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        let collector =
            Collector::start(child.stdout.take(), child.stderr.take(), self.tap.clone());
        let poll = cancel.poll();
        let token = cancel.token();
        // Cancelling the token wakes whichever of the waits below is under way.
        let _wake = token.map(|token| {
            let supervised = Arc::clone(&child.supervised);
            let collected = Arc::clone(&collector.shared);
            token.on_cancel(move || {
                supervised.wake();
                Collector::wake(&collected);
            })
        });

        let status = loop {
            match child.supervised.wait_event(poll, token) {
                Waited::Exited(status) => break status,
                Waited::TimedOut => return Err(self.timed_out_error()),
                Waited::Pending if cancel.is_cancelled() => {
                    child.terminate();
                    return Err(ChildError::Cancelled);
                }
                Waited::Pending => {}
            }
        };
        if child.timed_out() {
            return Err(self.timed_out_error());
        }
        let status = status.map_err(|source| ChildError::Wait {
            program: self.program_label(),
            source,
        })?;

        let since = collector.drain_clock();
        let remaining = || {
            self.drain_timeout
                .saturating_sub(collector.drain_clock().saturating_sub(since))
        };
        let complete = loop {
            let step = poll.map(|poll| Instant::now() + poll);
            let until = match (Instant::now().checked_add(remaining()), step) {
                (Some(drained_by), Some(step)) => Some(drained_by.min(step)),
                (drained_by, step) => drained_by.or(step),
            };
            if collector.wait_closed(until, token) {
                break true;
            }
            if remaining().is_zero() {
                break false;
            }
            if cancel.is_cancelled() {
                child.terminate();
                return Err(ChildError::Cancelled);
            }
        };
        let (stdout, stderr, failed) = collector.finish();
        Ok(ChildOutput {
            status,
            stdout,
            stderr,
            output_incomplete: !complete || failed,
        })
    }

    fn start(
        &self,
        stdin: Stdio,
        report: Option<supervisor::ExitReport>,
    ) -> Result<PipedChild, ChildError> {
        if let Some(dir) = &self.current_dir
            && !dir.is_dir()
        {
            return Err(ChildError::Spawn {
                program: self.program_label(),
                source: io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("the working directory {} doesn't exist", dir.display()),
                ),
            });
        }
        let mut child = self
            .command()
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| self.spawn_error(err))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let program = self
            .program
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        let supervised = Supervised::start(
            child,
            self.grace,
            self.timeout_at_start(),
            diagnostic_id(&program).to_owned(),
            report,
        )
        .map_err(|err| self.spawn_error(err))?;
        #[cfg(any(test, feature = "testing"))]
        if let (Some(armed), Some(timeout)) = (&self.timeout_armed_by, self.timeout) {
            let supervised = Arc::downgrade(&supervised);
            armed
                .on_cancel(move || {
                    if let Some(supervised) = supervised.upgrade() {
                        supervised.arm_timeout(timeout);
                    }
                })
                .keep();
        }
        Ok(PipedChild {
            stdin,
            stdout,
            stderr,
            supervised,
        })
    }

    /// The timeout counted from the child's start: none when a test arms it later.
    fn timeout_at_start(&self) -> Option<Duration> {
        #[cfg(any(test, feature = "testing"))]
        if self.timeout_armed_by.is_some() {
            return None;
        }
        self.timeout
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        if let Some(dir) = &self.current_dir {
            command.current_dir(dir);
        }
        if self.env_clear || !self.env_remove.is_empty() || !self.env_remove_prefixes.is_empty() {
            command.env_clear();
            if !self.env_clear {
                command.envs(std::env::vars_os().filter(|(name, _)| !self.removes_var(name)));
            }
        }
        command.envs(&self.env);
        sys::isolate(&mut command, self.new_session);
        #[cfg(unix)]
        if let Some(lease) = &self.lease {
            sys::inherit_lease(&mut command, lease.clone());
        }
        command
    }

    fn program_label(&self) -> String {
        self.program.display().to_string()
    }

    fn spawn_error(&self, source: io::Error) -> ChildError {
        if source.kind() == io::ErrorKind::NotFound {
            ChildError::NotFound {
                program: self.program_label(),
            }
        } else {
            ChildError::Spawn {
                program: self.program_label(),
                source,
            }
        }
    }

    fn timed_out_error(&self) -> ChildError {
        ChildError::TimedOut {
            program: self.program_label(),
            after: self.timeout.unwrap_or_default(),
        }
    }
}

/// Lists variable names but not their values, which can be secrets.
impl fmt::Debug for ChildCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("current_dir", &self.current_dir)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("env_clear", &self.env_clear)
            .field("env_remove", &self.env_remove)
            .field("env_remove_prefixes", &self.env_remove_prefixes)
            .field("stdin_bytes", &self.stdin_bytes.as_ref().map(Vec::len))
            .field("timeout", &self.timeout)
            .field("grace", &self.grace)
            .field("drain_timeout", &self.drain_timeout)
            .field("new_session", &self.new_session)
            .finish()
    }
}

/// What a [`ChildCommand::run`] child printed, and how it ended.
#[derive(Clone, PartialEq, Eq)]
pub struct ChildOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The pipes were still open [`ChildCommand::drain_timeout`] after the child exited,
    /// because something it left running in the background holds them, so output written after
    /// that isn't here. That process keeps running.
    pub output_incomplete: bool,
}

impl ChildOutput {
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// Stdout as UTF-8, with invalid bytes replaced by `U+FFFD`.
    pub fn stdout_text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.stdout)
    }

    /// Stderr as UTF-8, with invalid bytes replaced by `U+FFFD`.
    pub fn stderr_text(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.stderr)
    }
}

/// Gives the size of the output but not its content, which can hold secrets.
impl fmt::Debug for ChildOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildOutput")
            .field("status", &self.status)
            .field("stdout_len", &self.stdout.len())
            .field("stderr_len", &self.stderr.len())
            .field("output_incomplete", &self.output_incomplete)
            .finish()
    }
}

/// Why a child couldn't be run to completion.
#[derive(Debug)]
#[non_exhaustive]
pub enum ChildError {
    /// The program doesn't exist.
    NotFound { program: String },
    /// The program couldn't be started.
    Spawn { program: String, source: io::Error },
    /// [`ChildCommand::timeout`] passed, and the child's process group was stopped.
    TimedOut { program: String, after: Duration },
    /// The caller cancelled, and the child's process group was stopped.
    Cancelled,
    /// Waiting for the child failed.
    Wait { program: String, source: io::Error },
}

impl fmt::Display for ChildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { program } => write!(f, "`{program}` wasn't found"),
            Self::Spawn { program, source } => write!(f, "couldn't start `{program}`: {source}"),
            Self::TimedOut { program, after } => {
                write!(
                    f,
                    "`{program}` didn't finish within {}",
                    format_duration(*after)
                )
            }
            Self::Cancelled => f.write_str("cancelled"),
            Self::Wait { program, source } => {
                write!(f, "couldn't wait for `{program}`: {source}")
            }
        }
    }
}

impl std::error::Error for ChildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Wait { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn format_duration(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        format!("{}s", duration.as_secs())
    } else {
        format!("{}ms", duration.as_millis())
    }
}

/// A running child with piped stdin, stdout and stderr, from [`ChildCommand::spawn_piped`].
///
/// Take the pipes out of the fields. Waiting and stopping take `&self`, so one thread can block
/// in [`PipedChild::wait`] while another stops the child, or hand a [`ChildTerminator`] to a
/// cancel hook. Dropping the handle stops the child's process group if the child is still
/// running; once it has exited, whatever it left running is left alone.
pub struct PipedChild {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    supervised: Arc<Supervised>,
}

impl PipedChild {
    /// The child's pid, which is also its process group's id.
    pub fn pid(&self) -> u32 {
        self.supervised.pid()
    }

    /// Blocks until the child exits. Close stdin first (drop `stdin`) if the child reads it to
    /// the end.
    pub fn wait(&self) -> io::Result<ExitStatus> {
        self.supervised
            .wait_for_exit(None)
            .unwrap_or_else(|| Err(io::Error::other("the child was never waited for")))
    }

    /// Blocks until the child exits or `timeout` passes; `None` if it is still running.
    pub fn wait_timeout(&self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        self.supervised.wait_for_exit(Some(timeout)).transpose()
    }

    /// How the child ended, or `None` if it is still running.
    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.wait_timeout(Duration::ZERO)
    }

    /// Stops the child's process group: `SIGTERM` now, `SIGKILL` after the grace period. Returns
    /// at once. After the child has exited, this still stops what it left running, until the
    /// handle is dropped.
    pub fn terminate(&self) {
        self.supervised.terminate();
    }

    /// A handle that can stop the child from elsewhere, such as a cancel hook.
    pub fn terminator(&self) -> ChildTerminator {
        ChildTerminator {
            supervised: Arc::clone(&self.supervised),
        }
    }

    /// Whether [`ChildCommand::timeout`] passed and stopped the child.
    pub fn timed_out(&self) -> bool {
        self.supervised.timed_out()
    }
}

impl Drop for PipedChild {
    fn drop(&mut self) {
        self.supervised.release();
    }
}

impl fmt::Debug for PipedChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipedChild")
            .field("pid", &self.pid())
            .finish_non_exhaustive()
    }
}

/// Stops a [`PipedChild`] from another thread. Cloning is cheap.
#[derive(Clone)]
pub struct ChildTerminator {
    supervised: Arc<Supervised>,
}

impl ChildTerminator {
    pub fn pid(&self) -> u32 {
        self.supervised.pid()
    }

    /// As [`PipedChild::terminate`]. Does nothing once the child has been reaped.
    pub fn terminate(&self) {
        self.supervised.terminate();
    }
}

impl fmt::Debug for ChildTerminator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildTerminator")
            .field("pid", &self.pid())
            .finish()
    }
}

/// How a run learns that its caller cancelled.
#[derive(Clone, Copy)]
enum Cancel<'a> {
    Never,
    /// Asked every [`CANCEL_POLL`].
    Polled(&'a dyn Fn() -> bool),
    /// Wakes the run's waits the moment it is cancelled.
    Token(&'a CancelToken),
}

impl<'a> Cancel<'a> {
    fn is_cancelled(self) -> bool {
        match self {
            Self::Never => false,
            Self::Polled(cancelled) => cancelled(),
            Self::Token(token) => token.is_cancelled(),
        }
    }

    /// How long a wait may last before it asks again.
    fn poll(self) -> Option<Duration> {
        matches!(self, Self::Polled(_)).then_some(CANCEL_POLL)
    }

    fn token(self) -> Option<&'a CancelToken> {
        match self {
            Self::Token(token) => Some(token),
            Self::Never | Self::Polled(_) => None,
        }
    }
}

/// Reads stdout and stderr to the end on threads of their own.
struct Collector {
    shared: Arc<(Mutex<Collected>, Condvar)>,
}

struct Collected {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    open: usize,
    failed: bool,
    tap: Option<Tap>,
    writing: usize,
    idle_since: Instant,
    idle: Duration,
    /// Cleared once the caller has taken the output; later reads are thrown away.
    keep: bool,
    /// Runs in [`Collector::wait_closed`] just before it waits, with the state locked, so a test
    /// can cancel exactly while it waits.
    #[cfg(test)]
    on_wait: Option<Box<dyn Fn() + Send>>,
}

type Tap = Arc<dyn Fn(Pipe, &[u8]) + Send + Sync>;

/// Source pipe for ChildCommand::on_output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pipe {
    Stdout,
    Stderr,
}

impl Collector {
    fn start(stdout: Option<ChildStdout>, stderr: Option<ChildStderr>, tap: Option<Tap>) -> Self {
        let collector = Self {
            shared: Arc::new((
                Mutex::new(Collected {
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    open: usize::from(stdout.is_some()) + usize::from(stderr.is_some()),
                    keep: true,
                    tap,
                    failed: false,
                    writing: 0,
                    idle_since: Instant::now(),
                    idle: Duration::ZERO,
                    #[cfg(test)]
                    on_wait: None,
                }),
                Condvar::new(),
            )),
        };
        if let Some(stdout) = stdout {
            collector.read_in_background(stdout, Pipe::Stdout);
        }
        if let Some(stderr) = stderr {
            collector.read_in_background(stderr, Pipe::Stderr);
        }
        collector
    }

    fn read_in_background(&self, mut pipe: impl Read + Send + 'static, stream: Pipe) {
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            let (collected, closed) = &*shared;
            let mut chunk = [0_u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let mut state = lock(collected);
                        if state.keep {
                            match stream {
                                Pipe::Stdout => state.stdout.extend_from_slice(&chunk[..read]),
                                Pipe::Stderr => state.stderr.extend_from_slice(&chunk[..read]),
                            }
                            if let Some(tap) = state.tap.clone() {
                                if state.writing == 0 {
                                    let elapsed = state.idle_since.elapsed();
                                    state.idle += elapsed;
                                }
                                state.writing += 1;
                                // Cancellation also takes the state lock. Never hold
                                // it while waiting for a storage device.
                                drop(state);
                                let result =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        tap(stream, &chunk[..read])
                                    }));
                                let mut state = lock(collected);
                                state.writing -= 1;
                                state.idle_since = Instant::now();
                                if result.is_err() {
                                    state.failed = true;
                                    state.tap = None;
                                }
                                closed.notify_all();
                            }
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        lock(collected).failed = true;
                        break;
                    }
                }
            }
            lock(collected).open -= 1;
            closed.notify_all();
        });
    }

    /// Waits until both pipes have closed (`true`), or `until` passes or `cancel` is cancelled
    /// (`false`). A cancel only ends the wait if it then calls [`Collector::wake`].
    fn wait_closed(&self, until: Option<Instant>, cancel: Option<&CancelToken>) -> bool {
        let (collected, closed) = &*self.shared;
        let mut state = lock(collected);
        loop {
            if state.open == 0 {
                return true;
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return false;
            }
            let remaining = match until {
                None => None,
                Some(until) => match until.checked_duration_since(Instant::now()) {
                    Some(remaining) if !remaining.is_zero() => Some(remaining),
                    _ => return false,
                },
            };
            #[cfg(test)]
            if let Some(on_wait) = &state.on_wait {
                on_wait();
            }
            state = match remaining {
                None => closed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                Some(remaining) => closed
                    .wait_timeout(state, remaining)
                    .map(|(state, _)| state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner().0),
            };
        }
    }

    /// Wakes [`Collector::wait_closed`] to look at its token again. The state is locked first, so
    /// a wait that has just looked and is about to start doesn't miss it.
    fn wake(shared: &(Mutex<Collected>, Condvar)) {
        drop(lock(&shared.0));
        shared.1.notify_all();
    }

    /// Only count drain time outside the callbacks. A slow receiver
    /// must not trigger the timeout for an inherited pipe.
    fn drain_clock(&self) -> Duration {
        let state = lock(&self.shared.0);
        if state.writing == 0 {
            state.idle + state.idle_since.elapsed()
        } else {
            state.idle
        }
    }

    fn detach(&self) -> MutexGuard<'_, Collected> {
        let mut state = lock(&self.shared.0);
        state.keep = false;
        state.tap = None;
        while state.writing != 0 {
            state = self
                .shared
                .1
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state
    }

    /// Takes what was read so far; anything read later is thrown away.
    fn finish(self) -> (Vec<u8>, Vec<u8>, bool) {
        let mut collected = self.detach();
        (
            std::mem::take(&mut collected.stdout),
            std::mem::take(&mut collected.stderr),
            collected.failed,
        )
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        drop(self.detach());
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
