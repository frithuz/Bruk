//! A scripted process service that can also really run chosen programs.

use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use super::{FakeEnvironmentService, lock};
use crate::{
    CancelRegistration, CancelToken,
    services::{
        EnvironmentService, MINIMAL_ENV_VARS, PipedProcess, ProcessEnvMode, ProcessError,
        ProcessExit, ProcessOutput, ProcessService, ProcessSpec,
    },
};

const POLL: Duration = Duration::from_millis(5);

type Responder =
    Box<dyn Fn(&ProcessSpec) -> Option<Result<ProcessOutput, ProcessError>> + Send + Sync>;

enum Rule {
    Stub {
        program: String,
        args: Option<Vec<String>>,
        result: Result<ProcessOutput, ProcessError>,
    },
    Custom(Responder),
    Passthrough {
        program: String,
    },
}

enum Plan {
    Scripted(Result<ProcessOutput, ProcessError>),
    Real,
}

/// One call the module made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCall {
    pub spec: ProcessSpec,
    /// Made with [`ProcessService::spawn_piped`] rather than [`ProcessService::run`].
    pub piped: bool,
}

#[derive(Default)]
struct State {
    rules: Vec<Rule>,
    calls: Vec<ProcessCall>,
    login_shell_path: Vec<PathBuf>,
}

/// A [`ProcessService`] for tests.
///
/// Calls are answered by the most recently added rule that matches: a stub
/// ([`FakeProcessService::stub`]), a closure ([`FakeProcessService::respond_with`]), or a program
/// allowed to really run ([`FakeProcessService::allow_passthrough`]). A call nothing matches fails
/// with [`ProcessError::NotFound`], as for a program that isn't installed. Programs match by their
/// full path or their file name. Stubs answer piped spawns too, with their output as the
/// child's stdout and stderr.
///
/// Real processes get the environment [`FakeProcessService::resolve_env`] builds. They are
/// stopped when the [`CancelToken`] fires and, for [`ProcessService::run`], when
/// [`ProcessSpec::timeout_secs`] passes.
#[derive(Default)]
pub struct FakeProcessService {
    state: Mutex<State>,
    environment: Option<Arc<FakeEnvironmentService>>,
}

impl FakeProcessService {
    /// A service without session environments: [`ProcessEnvMode::Session`] fails.
    pub fn new() -> Self {
        Self::default()
    }

    /// A service that takes [`ProcessEnvMode::Session`] variables from `environment`.
    pub fn with_environment(environment: Arc<FakeEnvironmentService>) -> Self {
        Self {
            state: Mutex::default(),
            environment: Some(environment),
        }
    }

    /// Answers `program` run with exactly `args`.
    pub fn stub<I, S>(&self, program: &str, args: I, output: ProcessOutput)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        lock(&self.state).rules.push(Rule::Stub {
            program: program.to_owned(),
            args: Some(args.into_iter().map(Into::into).collect()),
            result: Ok(output),
        });
    }

    /// Answers `program` run with any arguments.
    pub fn stub_any_args(&self, program: &str, output: ProcessOutput) {
        lock(&self.state).rules.push(Rule::Stub {
            program: program.to_owned(),
            args: None,
            result: Ok(output),
        });
    }

    /// Fails every run of `program` with `error`.
    pub fn fail(&self, program: &str, error: ProcessError) {
        lock(&self.state).rules.push(Rule::Stub {
            program: program.to_owned(),
            args: None,
            result: Err(error),
        });
    }

    /// Answers calls `responder` returns `Some` for.
    pub fn respond_with<F>(&self, responder: F)
    where
        F: Fn(&ProcessSpec) -> Option<Result<ProcessOutput, ProcessError>> + Send + Sync + 'static,
    {
        lock(&self.state)
            .rules
            .push(Rule::Custom(Box::new(responder)));
    }

    /// Really runs `program` (a path or a file name), such as a fake agent binary built for tests.
    pub fn allow_passthrough(&self, program: impl Into<String>) {
        lock(&self.state).rules.push(Rule::Passthrough {
            program: program.into(),
        });
    }

    /// What [`ProcessService::login_shell_path`] returns; empty by default.
    pub fn set_login_shell_path<I, P>(&self, path: I)
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        lock(&self.state).login_shell_path = path.into_iter().map(Into::into).collect();
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<ProcessCall> {
        lock(&self.state).calls.clone()
    }

    /// The spec of every call so far, in order.
    pub fn specs(&self) -> Vec<ProcessSpec> {
        lock(&self.state)
            .calls
            .iter()
            .map(|call| call.spec.clone())
            .collect()
    }

    /// The environment a real child of `spec` gets: [`MINIMAL_ENV_VARS`] from this process,
    /// the session's variables for [`ProcessEnvMode::Session`], then [`ProcessSpec::env`], minus
    /// what the spec removes.
    pub fn resolve_env(
        &self,
        spec: &ProcessSpec,
    ) -> Result<BTreeMap<String, String>, ProcessError> {
        let mut env: BTreeMap<String, String> = MINIMAL_ENV_VARS
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .collect();
        if let ProcessEnvMode::Session(token) = &spec.env_mode {
            let environment =
                self.environment
                    .as_ref()
                    .ok_or_else(|| ProcessError::InvalidSpec {
                        message:
                            "this FakeProcessService has no environment service for session tokens"
                                .to_owned(),
                    })?;
            let vars = environment
                .agent_env(token)
                .map_err(|err| ProcessError::InvalidSpec {
                    message: err.to_string(),
                })?;
            env.extend(vars.into_inner());
        }
        env.extend(spec.env.clone());
        env.retain(|name, _| !spec.removes_var(name));
        Ok(env)
    }

    fn plan(&self, spec: &ProcessSpec, piped: bool) -> Option<Plan> {
        let mut state = lock(&self.state);
        state.calls.push(ProcessCall {
            spec: spec.clone(),
            piped,
        });
        state.rules.iter().rev().find_map(|rule| match rule {
            Rule::Stub {
                program,
                args,
                result,
            } if program_matches(program, spec)
                && args.as_ref().is_none_or(|args| *args == spec.args) =>
            {
                Some(Plan::Scripted(result.clone()))
            }
            Rule::Custom(responder) => responder(spec).map(Plan::Scripted),
            Rule::Passthrough { program } if program_matches(program, spec) => Some(Plan::Real),
            _ => None,
        })
    }

    fn command(&self, spec: &ProcessSpec) -> Result<Command, ProcessError> {
        let env = self.resolve_env(spec)?;
        let mut command = Command::new(&spec.program);
        command.args(&spec.args).env_clear().envs(&env);
        if let Some(dir) = &spec.current_dir {
            command.current_dir(dir);
        }
        Ok(command)
    }

    fn run_real(
        &self,
        spec: &ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<ProcessOutput, ProcessError> {
        let mut command = self.command(spec)?;
        command
            .stdin(if spec.stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|err| spawn_error(spec, err))?;
        if let (Some(bytes), Some(mut stdin)) = (spec.stdin_bytes.clone(), child.stdin.take()) {
            thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        let stdout = child.stdout.take().map(read_in_background);
        let stderr = child.stderr.take().map(read_in_background);
        let status = wait_for(&mut child, spec, cancel)?;
        Ok(ProcessOutput::new(status, collect(stdout), collect(stderr)))
    }

    fn spawn_real(
        &self,
        spec: &ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let mut command = self.command(spec)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|err| spawn_error(spec, err))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let pid = child.id();
        let child = Arc::new(Mutex::new(child));
        let on_cancel = {
            let child = child.clone();
            cancel.on_cancel(move || {
                let _ = lock(&child).kill();
            })
        };
        Ok(Box::new(RealProcess {
            pid,
            child,
            stdin: Mutex::new(stdin),
            stdout: Mutex::new(stdout),
            stderr: Mutex::new(stderr),
            _on_cancel: on_cancel,
        }))
    }
}

fn program_matches(pattern: &str, spec: &ProcessSpec) -> bool {
    spec.program == Path::new(pattern) || spec.program_name() == pattern
}

fn spawn_error(spec: &ProcessSpec, err: io::Error) -> ProcessError {
    if err.kind() == io::ErrorKind::NotFound {
        ProcessError::NotFound {
            program: spec.program.display().to_string(),
        }
    } else {
        ProcessError::SpawnFailed {
            program: spec.program.display().to_string(),
            message: err.to_string(),
        }
    }
}

fn io_error(err: io::Error) -> ProcessError {
    ProcessError::Io {
        message: err.to_string(),
    }
}

fn exit_of(status: ExitStatus) -> ProcessExit {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return ProcessExit::killed(signal);
        }
    }
    ProcessExit::exited(status.code().unwrap_or(-1))
}

fn read_in_background<R: Read + Send + 'static>(mut reader: R) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    })
}

fn collect(handle: Option<JoinHandle<Vec<u8>>>) -> String {
    handle
        .and_then(|handle| handle.join().ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

fn wait_for(
    child: &mut Child,
    spec: &ProcessSpec,
    cancel: &CancelToken,
) -> Result<ProcessExit, ProcessError> {
    let deadline = spec
        .timeout_secs
        .map(|secs| Instant::now() + Duration::from_secs(secs));
    loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            return Ok(exit_of(status));
        }
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcessError::Cancelled);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ProcessError::TimedOut {
                program: spec.program_name(),
                after_secs: spec.timeout_secs.unwrap_or_default(),
            });
        }
        cancel.wait_timeout(POLL);
    }
}

impl ProcessService for FakeProcessService {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        let plan = self.plan(&spec, false);
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        match plan {
            Some(Plan::Scripted(result)) => result,
            Some(Plan::Real) => self.run_real(&spec, cancel),
            None => Err(ProcessError::NotFound {
                program: spec.program.display().to_string(),
            }),
        }
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let plan = self.plan(&spec, true);
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        match plan {
            Some(Plan::Scripted(result)) => {
                result.map(|output| Box::new(ScriptedProcess::new(output)) as Box<dyn PipedProcess>)
            }
            Some(Plan::Real) => self.spawn_real(&spec, cancel),
            None => Err(ProcessError::NotFound {
                program: spec.program.display().to_string(),
            }),
        }
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        Ok(lock(&self.state).login_shell_path.clone())
    }
}

/// A real child process.
struct RealProcess {
    pid: u32,
    child: Arc<Mutex<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<ChildStdout>>,
    stderr: Mutex<Option<ChildStderr>>,
    _on_cancel: CancelRegistration,
}

impl PipedProcess for RealProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
        lock(&self.stdin)
            .take()
            .map(|stdin| Box::new(stdin) as Box<dyn Write + Send>)
    }

    fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stdout)
            .take()
            .map(|stdout| Box::new(stdout) as Box<dyn Read + Send>)
    }

    fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stderr)
            .take()
            .map(|stderr| Box::new(stderr) as Box<dyn Read + Send>)
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "polls the child's exit, so terminate can take the child meanwhile: a child has no wait that gives up"
    )]
    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        loop {
            if let Some(exit) = self.try_wait()? {
                return Ok(exit);
            }
            thread::sleep(POLL);
        }
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        lock(&self.child)
            .try_wait()
            .map(|status| status.map(exit_of))
            .map_err(io_error)
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        let mut child = lock(&self.child);
        if child.try_wait().map_err(io_error)?.is_none() {
            child.kill().map_err(io_error)?;
            let _ = child.wait();
        }
        Ok(())
    }
}

impl Drop for RealProcess {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

/// A stubbed piped process: its output is readable at once and it has already exited.
struct ScriptedProcess {
    stdin: AtomicBool,
    stdout: Mutex<Option<Vec<u8>>>,
    stderr: Mutex<Option<Vec<u8>>>,
    exit: ProcessExit,
}

impl ScriptedProcess {
    fn new(output: ProcessOutput) -> Self {
        Self {
            stdin: AtomicBool::new(true),
            stdout: Mutex::new(Some(output.stdout.into_bytes())),
            stderr: Mutex::new(Some(output.stderr.into_bytes())),
            exit: output.status,
        }
    }
}

impl PipedProcess for ScriptedProcess {
    fn pid(&self) -> u32 {
        0
    }

    fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
        self.stdin
            .swap(false, Ordering::SeqCst)
            .then(|| Box::new(io::sink()) as Box<dyn Write + Send>)
    }

    fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stdout)
            .take()
            .map(|bytes| Box::new(Cursor::new(bytes)) as Box<dyn Read + Send>)
    }

    fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stderr)
            .take()
            .map(|bytes| Box::new(Cursor::new(bytes)) as Box<dyn Read + Send>)
    }

    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        Ok(self.exit)
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        Ok(Some(self.exit))
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        Ok(())
    }
}
