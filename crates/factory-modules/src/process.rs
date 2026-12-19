//! Starting processes for modules, through the shared child-process helper (BRUK-16).
//!
//! Every module process leads its own process group in a new session (no controlling terminal),
//! is stopped with `SIGTERM` then `SIGKILL` when its `CancelToken` fires or its deadline passes,
//! and is on the list Bruk stops when it quits. Its environment is built from scratch, never
//! inherited, so nothing ambient (`*_KEY`, `*_TOKEN`, ...) reaches it by accident.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::PathBuf,
    process::{ChildStderr, ChildStdin, ChildStdout, ExitStatus},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelRegistration, CancelToken, ModuleId,
    services::{
        MINIMAL_ENV_VARS, PipedProcess, ProcessEnvMode, ProcessError, ProcessExit, ProcessOutput,
        ProcessService, ProcessSpec, SessionEnvToken, diagnostic_id,
    },
};
use factory_secrets::SecretRedactor;
use factory_types::{ChildCommand, ChildError, ChildTerminator, PipedChild, SSH_AUTH_SOCK_ENV};

use crate::{
    environment::{SessionEnvRegistry, SessionEnvironment},
    lock,
};

/// Bruk's own credentials, removed from every module process whatever it asks for.
pub const INTERNAL_ENV_VARS: &[&str] = &["GH_TOKEN"];

/// Prefixes of credentials no module should get (1Password's `OP_SERVICE_ACCOUNT_TOKEN` and
/// `OP_CONNECT_*`), removed from every module process.
pub const INTERNAL_ENV_PREFIXES: &[&str] = &["OP_"];

pub(crate) fn is_internal(name: &str) -> bool {
    INTERNAL_ENV_VARS.contains(&name)
        || INTERNAL_ENV_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// A redactor for the values of Bruk's own credentials, and the others no module should get, among
/// `vars` (Bruk's environment): [`INTERNAL_ENV_VARS`] and [`INTERNAL_ENV_PREFIXES`], each under its
/// name. No module process
/// gets them, but built-in modules run in Bruk's process and could read them, so the host removes
/// them from what modules say
/// ([`ModuleHostConfig::with_app_redactor`](crate::ModuleHostConfig::with_app_redactor)).
pub fn internal_credentials_redactor(
    vars: impl IntoIterator<Item = (String, String)>,
) -> SecretRedactor {
    SecretRedactor::from_raw_pairs(vars.into_iter().filter(|(name, _)| is_internal(name)))
}

/// The variable from Bruk's own environment, with the user's home folder as a fallback for
/// `HOME`, which every module process gets.
pub(crate) fn host_var(name: &str) -> Option<String> {
    std::env::var(name).ok().or_else(|| {
        (name == "HOME")
            .then(dirs::home_dir)
            .flatten()
            .map(|home| home.display().to_string())
    })
}

/// The environment a module process gets.
///
/// - [`MINIMAL_ENV_VARS`] from Bruk's own environment, and nothing else from it.
/// - For a session: its `PATH` in place of Bruk's when it has one (the login shell's, BRUK-225),
///   its `SSH_AUTH_SOCK` (or Bruk's), plain project variables and "Agent and steps" secrets, which
///   win over that `PATH`.
/// - [`ProcessSpec::env`] on top, minus [`ProcessSpec::env_remove`] and
///   [`ProcessSpec::env_remove_prefixes`].
/// - Bruk's own credentials and the others no module should get ([`INTERNAL_ENV_VARS`],
///   [`INTERNAL_ENV_PREFIXES`]) and the session's stripped names are always removed.
/// - `HOME` is always the user's real home folder: nothing can change or remove it, because the
///   agents find their macOS Keychain items through it.
pub(crate) fn child_environment(
    spec: &ProcessSpec,
    session: Option<&SessionEnvironment>,
    host_var: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = MINIMAL_ENV_VARS
        .iter()
        .filter_map(|name| host_var(name).map(|value| ((*name).to_owned(), value)))
        .collect();
    let home = env.get("HOME").cloned();

    if let Some(session) = session {
        if let Some(path) = session.path() {
            env.insert("PATH".to_owned(), path.to_owned());
        }
        if let Some(sock) = session
            .ssh_auth_sock()
            .map(str::to_owned)
            .or_else(|| host_var(SSH_AUTH_SOCK_ENV))
        {
            env.insert(SSH_AUTH_SOCK_ENV.to_owned(), sock);
        }
        env.extend(session.agent_env());
    }
    env.extend(
        spec.env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );

    env.retain(|name, _| {
        !spec.removes_var(name)
            && !is_internal(name)
            && !session.is_some_and(|session| session.stripped().contains(name))
    });
    match home {
        Some(home) => {
            env.insert("HOME".to_owned(), home);
        }
        None => {
            env.remove("HOME");
        }
    }
    env
}

fn process_error(err: ChildError) -> ProcessError {
    match err {
        ChildError::NotFound { program } => ProcessError::NotFound { program },
        ChildError::Spawn { program, source } => ProcessError::SpawnFailed {
            program,
            message: source.to_string(),
        },
        ChildError::TimedOut { program, after } => ProcessError::TimedOut {
            program,
            after_secs: after.as_secs(),
        },
        ChildError::Cancelled => ProcessError::Cancelled,
        other => ProcessError::Io {
            message: other.to_string(),
        },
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

/// The processes each session's agent started, so the host can stop them when the agent doesn't
/// stop by itself.
#[derive(Default)]
pub(crate) struct ProcessTracker {
    by_session: Mutex<BTreeMap<String, Vec<ChildTerminator>>>,
}

impl ProcessTracker {
    fn track(&self, token: &SessionEnvToken, terminator: ChildTerminator) {
        lock(&self.by_session)
            .entry(token.as_str().to_owned())
            .or_default()
            .push(terminator);
    }

    /// Stops every process group started with `token`'s environment that is still running, and
    /// forgets them. Returns how many processes were tracked.
    pub(crate) fn stop_session(&self, token: &SessionEnvToken) -> usize {
        let terminators = lock(&self.by_session)
            .remove(token.as_str())
            .unwrap_or_default();
        for terminator in &terminators {
            terminator.terminate();
        }
        terminators.len()
    }

    /// Stops the session's processes but keeps tracking them, for a Stop that the agent ignored.
    pub(crate) fn terminate_session(&self, token: &SessionEnvToken) {
        if let Some(terminators) = lock(&self.by_session).get(token.as_str()) {
            for terminator in terminators {
                terminator.terminate();
            }
        }
    }
}

/// [`ProcessService`] for one module.
pub(crate) struct HostProcessService {
    module_id: ModuleId,
    sessions: Arc<SessionEnvRegistry>,
    tracker: Arc<ProcessTracker>,
    /// What [`ProcessService::login_shell_path`] answers instead of asking the login shell.
    tool_path: Option<Arc<[PathBuf]>>,
    /// What a second of a spec's timeout lasts, for tests that don't wait seconds for one.
    #[cfg(test)]
    timeout_unit: Option<Duration>,
}

impl HostProcessService {
    pub(crate) fn new(
        module_id: ModuleId,
        sessions: Arc<SessionEnvRegistry>,
        tracker: Arc<ProcessTracker>,
    ) -> Self {
        Self {
            module_id,
            sessions,
            tracker,
            tool_path: None,
            #[cfg(test)]
            timeout_unit: None,
        }
    }

    /// Makes each second of a spec's timeout last `unit`.
    #[cfg(test)]
    fn with_timeout_unit(mut self, unit: Duration) -> Self {
        self.timeout_unit = Some(unit);
        self
    }

    /// How long a spec's timeout of `secs` lasts: that many seconds, but in tests that may be
    /// shorter.
    fn timeout(&self, secs: u64) -> Duration {
        #[cfg(test)]
        if let Some(unit) = self.timeout_unit {
            return unit.saturating_mul(u32::try_from(secs).unwrap_or(u32::MAX));
        }
        Duration::from_secs(secs)
    }

    pub(crate) fn with_tool_path(mut self, tool_path: Option<Arc<[PathBuf]>>) -> Self {
        self.tool_path = tool_path;
        self
    }

    fn command(
        &self,
        spec: &ProcessSpec,
    ) -> Result<(ChildCommand, Option<SessionEnvToken>), ProcessError> {
        let (session, token) = match &spec.env_mode {
            ProcessEnvMode::Minimal => (None, None),
            ProcessEnvMode::Session(token) => {
                let session = self.sessions.resolve(&self.module_id, token).ok_or_else(|| {
                    ProcessError::InvalidSpec {
                        message: "This environment wasn't issued to this module or its session has ended.".into(),
                    }
                })?;
                (Some(session), Some(token.clone()))
            }
            other => {
                return Err(ProcessError::InvalidSpec {
                    message: format!("this Bruk can't start processes with {other:?}"),
                });
            }
        };
        if spec.env.contains_key("HOME") {
            log::warn!(
                target: "bruk::modules",
                "module={} program={} ignored=HOME reason=home_is_always_the_users",
                self.module_id,
                diagnostic_id(&spec.program_name())
            );
        }
        let env = child_environment(spec, session.as_deref(), &host_var);
        for name in &spec.required_env {
            if !env.contains_key(name) || env.get(name) != spec.env.get(name) {
                return Err(ProcessError::InvalidSpec {
                    message: format!(
                        "The process requires {name}, which the host environment policy overrides"
                    ),
                });
            }
        }
        let mut command = ChildCommand::new(&spec.program)
            .args(&spec.args)
            .env_clear()
            .envs(env)
            .new_session();
        if let Some(dir) = &spec.current_dir {
            command = command.current_dir(dir);
        }
        if let Some(secs) = spec.timeout_secs {
            command = command.timeout(self.timeout(secs));
        }
        if let Some(bytes) = &spec.stdin_bytes {
            command = command.stdin_bytes(bytes.clone());
        }
        Ok((command, token))
    }
}

/// Only the executable's basename and typed outcomes cross the logging boundary.
#[derive(Clone)]
struct ProcessLog {
    module: ModuleId,
    program: String,
    started: Instant,
}

impl ProcessLog {
    fn start(module: &ModuleId, spec: &ProcessSpec, piped: bool) -> Self {
        let program = diagnostic_id(&spec.program_name()).to_owned();
        log::info!(target: "bruk::modules", "process.start module={module} program={program} piped={piped}");
        Self {
            module: module.clone(),
            program,
            started: Instant::now(),
        }
    }

    fn exited(&self, pid: Option<u32>, status: ExitStatus) {
        let exit = exit_of(status);
        log::info!(target: "bruk::modules",
            "process.exited module={} program={} pid={} exit={} signal={} ms={}",
            self.module, self.program, pid.map_or_else(|| "-".into(), |id| id.to_string()),
            exit.code.map_or_else(|| "-".into(), |code| code.to_string()),
            exit.signal.map_or_else(|| "-".into(), |signal| signal.to_string()),
            self.started.elapsed().as_millis());
    }

    fn failed(&self, err: &ProcessError) {
        let (event, kind) = match err {
            ProcessError::NotFound { .. } => ("spawn_failed", "not_found"),
            ProcessError::InvalidSpec { .. } => ("spawn_failed", "invalid_spec"),
            ProcessError::TimedOut { .. } => ("timed_out", "timeout"),
            ProcessError::Cancelled => ("cancelled", "cancelled"),
            ProcessError::Io { .. } => ("failed", "io"),
            ProcessError::Denied { .. } => ("spawn_failed", "denied"),
            _ => ("spawn_failed", "spawn"),
        };
        log::warn!(target: "bruk::modules", "process.{event} module={} program={} error_kind={kind} ms={}",
            self.module, self.program, self.started.elapsed().as_millis());
    }
}

impl ProcessService for HostProcessService {
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        let record = ProcessLog::start(&self.module_id, &spec, false);
        let output = self
            .command(&spec)
            .and_then(|(command, token)| {
                let Some(token) = token else {
                    return command.run_with_cancel(cancel).map_err(process_error);
                };
                let stop = CancelToken::new();
                let on_cancel = stop.clone();
                let _caller = cancel.on_cancel(move || on_cancel.cancel());
                let on_retire = stop.clone();
                let _session = self
                    .sessions
                    .retired(&self.module_id, &token)
                    .on_cancel(move || on_retire.cancel());
                command.run_with_cancel(&stop).map_err(process_error)
            })
            .inspect_err(|err| record.failed(err))?;
        record.exited(None, output.status);
        Ok(ProcessOutput::new(
            exit_of(output.status),
            output.stdout_text(),
            output.stderr_text(),
        ))
    }

    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.spawn_piped_with_exit(spec, cancel, Box::new(|_, _| {}))
    }

    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        let record = ProcessLog::start(&self.module_id, &spec, true);
        if cancel.is_cancelled() {
            record.failed(&ProcessError::Cancelled);
            return Err(ProcessError::Cancelled);
        }
        let (command, token) = self.command(&spec).inspect_err(|err| record.failed(err))?;
        let exit_log = record.clone();
        let mut child = command.spawn_piped_with_exit(move |pid, status, timed_out| {
            report(pid, status.as_ref().ok().copied().map(exit_of));
            if timed_out {
                log::warn!(target: "bruk::modules", "process.timed_out module={} program={} pid={pid} ms={}",
                    exit_log.module, exit_log.program, exit_log.started.elapsed().as_millis());
            } else {
                match status {
                    Ok(status) => exit_log.exited(Some(pid), status),
                    Err(err) => exit_log.failed(&io_error(err)),
                }
            }
        }).map_err(process_error).inspect_err(|err| record.failed(err))?;
        log::info!(target: "bruk::modules", "process.spawned module={} program={} pid={}",
            self.module_id, record.program, child.pid());
        let terminator = child.terminator();
        if let Some(token) = &token {
            self.tracker.track(token, terminator.clone());
            let tracker = self.tracker.clone();
            let session = token.clone();
            self.sessions
                .retired(&self.module_id, token)
                .on_cancel(move || {
                    tracker.stop_session(&session);
                })
                .keep();
        }
        let hook = cancel.on_cancel(move || terminator.terminate());
        Ok(Box::new(HostPipedProcess {
            stdin: Mutex::new(child.stdin.take()),
            stdout: Mutex::new(child.stdout.take()),
            stderr: Mutex::new(child.stderr.take()),
            program: spec.program_name(),
            timeout_secs: spec.timeout_secs,
            cancel: cancel.clone(),
            _hook: hook,
            child,
        }))
    }

    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError> {
        if let Some(path) = &self.tool_path {
            return Ok(path.to_vec());
        }
        factory_types::login_shell_path().map_err(|err| ProcessError::Io {
            message: err.to_string(),
        })
    }
}

struct HostPipedProcess {
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<ChildStdout>>,
    stderr: Mutex<Option<ChildStderr>>,
    program: String,
    timeout_secs: Option<u64>,
    cancel: CancelToken,
    _hook: CancelRegistration,
    /// Last, so the pipes close before the child is let go of.
    child: PipedChild,
}

impl HostPipedProcess {
    fn ended(&self, status: ExitStatus) -> Result<ProcessExit, ProcessError> {
        if self.child.timed_out() {
            return Err(ProcessError::TimedOut {
                program: self.program.clone(),
                after_secs: self.timeout_secs.unwrap_or_default(),
            });
        }
        if self.cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        Ok(exit_of(status))
    }
}

fn io_error(err: std::io::Error) -> ProcessError {
    ProcessError::Io {
        message: err.to_string(),
    }
}

impl PipedProcess for HostPipedProcess {
    fn pid(&self) -> u32 {
        self.child.pid()
    }

    fn take_stdin(&self) -> Option<Box<dyn Write + Send>> {
        lock(&self.stdin)
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Write + Send>)
    }

    fn take_stdout(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stdout)
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>)
    }

    fn take_stderr(&self) -> Option<Box<dyn Read + Send>> {
        lock(&self.stderr)
            .take()
            .map(|pipe| Box::new(pipe) as Box<dyn Read + Send>)
    }

    fn wait(&self) -> Result<ProcessExit, ProcessError> {
        let status = self.child.wait().map_err(io_error)?;
        self.ended(status)
    }

    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError> {
        match self.child.try_wait().map_err(io_error)? {
            Some(status) => self.ended(status).map(Some),
            None => Ok(None),
        }
    }

    fn terminate(&self) -> Result<(), ProcessError> {
        self.child.terminate();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str) -> Option<String> {
        match name {
            "PATH" => Some("/usr/bin:/bin".into()),
            "HOME" => Some("/Users/dev".into()),
            "LANG" => Some("en_US.UTF-8".into()),
            "SSH_AUTH_SOCK" => Some("/tmp/agent.sock".into()),
            "OPENAI_API_KEY" => Some("sk-ambient".into()),
            _ => None,
        }
    }

    #[test]
    fn inherited_telemetry_does_not_enter_antigravity_or_its_commands() {
        let canaries = [
            "TRACEPARENT",
            "TRACESTATE",
            "BAGGAGE",
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_HEADERS",
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
            "OTEL_RESOURCE_ATTRIBUTES",
        ];
        let ambient = |name: &str| {
            if canaries.contains(&name) {
                Some("canary".to_owned())
            } else {
                host(name)
            }
        };
        let session = SessionEnvironment::new();
        for program in ["antigravity", "sh", "chat-mcp-relay"] {
            let env = child_environment(&ProcessSpec::new(program), Some(&session), &ambient);
            assert!(canaries.iter().all(|key| !env.contains_key(*key)));
        }
    }

    #[test]
    fn the_internal_credentials_redactor_covers_only_bruks_own_credentials() {
        let redactor = internal_credentials_redactor(
            [
                ("GH_TOKEN", "ghp_internal_0123456789"),
                ("OP_SERVICE_ACCOUNT_TOKEN", "ops_service_account_0123"),
                ("OP_CONNECT_TOKEN", "op_connect_token_0123"),
                ("OPENAI_API_KEY", "sk-ambient-0123456789"),
                ("PATH", "/usr/bin:/bin:/usr/local/bin"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
        );
        assert_eq!(
            redactor.redact(
                "ghp_internal_0123456789 ops_service_account_0123 op_connect_token_0123 \
                 sk-ambient-0123456789 /usr/bin:/bin:/usr/local/bin"
            ),
            "[secret:GH_TOKEN] [secret:OP_SERVICE_ACCOUNT_TOKEN] [secret:OP_CONNECT_TOKEN] \
             sk-ambient-0123456789 /usr/bin:/bin:/usr/local/bin"
        );
        assert!(internal_credentials_redactor(Vec::new()).is_empty());
    }

    #[test]
    fn minimal_processes_get_only_the_minimal_variables_and_their_own() {
        let spec = ProcessSpec::new("node").with_env("CODEX_HOME", "/data/codex");
        let env = child_environment(&spec, None, &host);
        assert_eq!(
            env.keys().collect::<Vec<_>>(),
            ["CODEX_HOME", "HOME", "LANG", "PATH"]
        );
        assert!(!env.contains_key("OPENAI_API_KEY"));
        assert!(!env.contains_key("SSH_AUTH_SOCK"));
    }

    #[test]
    fn session_processes_get_the_session_without_brukss_credentials() {
        let session = SessionEnvironment::new()
            .with_plain_var("REGION", "eu")
            .with_secret("LINEAR_API_KEY", "lin_api_0123456789")
            .with_secret("GH_TOKEN", "ghp_0123456789")
            .with_secret("EXCLUDED_SECRET", "excluded_0123456789")
            .with_stripped("EXCLUDED_SECRET");
        let spec = ProcessSpec::new("claude")
            .with_env("OP_SERVICE_ACCOUNT_TOKEN", "ops_0123456789")
            .with_env("CLAUDE_CONFIG_DIR", "/data/claude");
        let env = child_environment(&spec, Some(&session), &host);

        assert_eq!(env["REGION"], "eu");
        assert_eq!(env["LINEAR_API_KEY"], "lin_api_0123456789");
        assert_eq!(env["SSH_AUTH_SOCK"], "/tmp/agent.sock");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/data/claude");
        for gone in [
            "GH_TOKEN",
            "OP_SERVICE_ACCOUNT_TOKEN",
            "EXCLUDED_SECRET",
            "OPENAI_API_KEY",
        ] {
            assert!(!env.contains_key(gone), "{gone} leaked");
        }
    }

    #[test]
    fn the_session_socket_wins_and_removals_apply_to_the_final_environment() {
        let session = SessionEnvironment::new()
            .with_ssh_auth_sock("/Users/dev/.1password/agent.sock")
            .with_plain_var("npm_config_registry", "https://mirror.example");
        let spec = ProcessSpec::new("pnpm")
            .with_env("NPM_CONFIG_CACHE", "/cache")
            .with_env_remove_prefix("npm_config_")
            .with_env_remove("LANG");
        let env = child_environment(&spec, Some(&session), &host);
        assert_eq!(env["SSH_AUTH_SOCK"], "/Users/dev/.1password/agent.sock");
        assert!(!env.contains_key("npm_config_registry"));
        assert!(!env.contains_key("NPM_CONFIG_CACHE"));
        assert!(!env.contains_key("LANG"));
    }

    #[test]
    fn a_kept_variable_survives_its_prefix() {
        let session = SessionEnvironment::new()
            .with_plain_var("PNPM_CONFIG_REGISTRY", "https://mirror.example");
        let spec = ProcessSpec::new("pnpm")
            .with_env("PNPM_CONFIG_HOME", "/cache/pnpm/home")
            .with_env_remove_prefix("pnpm_config_")
            .with_env_keep("PNPM_CONFIG_HOME");
        let env = child_environment(&spec, Some(&session), &host);
        assert_eq!(env["PNPM_CONFIG_HOME"], "/cache/pnpm/home");
        assert!(!env.contains_key("PNPM_CONFIG_REGISTRY"));
    }

    /// A session's `PATH` (the login shell's) replaces Bruk's own, a `PATH` among the project's
    /// variables wins over it, and one the module sets wins over both (BRUK-225).
    #[test]
    fn the_sessions_path_replaces_bruks_and_the_project_and_module_can_set_their_own() {
        let login = "/opt/homebrew/bin:/Users/dev/Library/pnpm:/usr/bin:/bin";
        let session = SessionEnvironment::new().with_path(login);
        let spec = ProcessSpec::new("claude");
        assert_eq!(
            child_environment(&spec, Some(&session), &host)["PATH"],
            login
        );

        let session = session.with_plain_var("PATH", "/project/bin:/usr/bin");
        assert_eq!(
            child_environment(&spec, Some(&session), &host)["PATH"],
            "/project/bin:/usr/bin"
        );

        let spec = spec.with_env("PATH", "/module/bin");
        assert_eq!(
            child_environment(&spec, Some(&session), &host)["PATH"],
            "/module/bin"
        );

        // Without a path of its own, a session's processes get Bruk's, as a minimal one does.
        let spec = ProcessSpec::new("claude");
        assert_eq!(
            child_environment(&spec, Some(&SessionEnvironment::new()), &host)["PATH"],
            "/usr/bin:/bin"
        );
        assert_eq!(
            child_environment(&spec, None, &host)["PATH"],
            "/usr/bin:/bin"
        );
    }

    #[test]
    fn home_is_always_the_users_real_home() {
        let session = SessionEnvironment::new().with_plain_var("HOME", "/elsewhere");
        let spec = ProcessSpec::new("codex")
            .with_env("HOME", "/data/fake-home")
            .with_env_remove("HOME");
        let env = child_environment(&spec, Some(&session), &host);
        assert_eq!(env["HOME"], "/Users/dev");
    }

    #[cfg(unix)]
    mod real {
        use std::io::{BufRead, BufReader};

        use super::*;
        use crate::environment::SessionEnvRegistry;

        fn service(module: &'static str) -> (HostProcessService, Arc<SessionEnvRegistry>) {
            let sessions = SessionEnvRegistry::new();
            let service = HostProcessService::new(
                ModuleId::from_static(module),
                sessions.clone(),
                Arc::new(ProcessTracker::default()),
            );
            (service, sessions)
        }

        #[test]
        fn command_outcomes_omit_inputs_and_output() {
            let (service, _) = service("bruk.test");
            let spec = ProcessSpec::new("/bin/sh")
                .with_args(["-c", "echo output-secret; exit 7"])
                .with_env("PASSWORD", "env-secret")
                .with_stdin_bytes(b"stdin-secret".to_vec());
            let logged = crate::log::capture("bruk::modules", || {
                service.run(spec, &CancelToken::new()).unwrap();
                let missing = ProcessSpec::new("/missing/private-path/missing-tool");
                assert!(service.run(missing, &CancelToken::new()).is_err());
                let malformed = ProcessSpec::new("/bin/tool --token=malformed-secret");
                assert!(service.run(malformed, &CancelToken::new()).is_err());
            });
            assert!(
                logged.contains(
                    "process.exited module=bruk.test program=sh pid=- exit=7 signal=- ms="
                )
            );
            assert!(logged.contains("process.spawn_failed module=bruk.test program=missing-tool error_kind=not_found ms="));
            assert!(
                !logged.contains("secret") && !logged.contains("private-path"),
                "{logged}"
            );
        }

        #[test]
        fn a_piped_child_reports_its_exit_even_when_nobody_waits() {
            let (service, _) = service("bruk.test");
            let (tx, rx) = std::sync::mpsc::channel();
            let child = service
                .spawn_piped_with_exit(
                    ProcessSpec::new("/bin/sh").with_args(["-c", "exit 42"]),
                    &CancelToken::new(),
                    Box::new(move |pid, status| tx.send((pid, status)).unwrap()),
                )
                .unwrap();
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                (child.pid(), Some(ProcessExit::exited(42)))
            );
            assert_eq!(child.wait().unwrap(), ProcessExit::exited(42));
        }

        #[test]
        fn runs_with_the_session_environment() {
            let (service, sessions) = service("bruk.test");
            let lease = sessions.register(
                &ModuleId::from_static("bruk.test"),
                SessionEnvironment::new().with_plain_var("GREETING", "hello"),
            );
            let mut spec = ProcessSpec::new("/bin/sh");
            spec.args = vec!["-c".into(), "printf '%s' \"$GREETING\"".into()];
            spec.env_mode = ProcessEnvMode::Session(lease.token().clone());
            let output = service.run(spec, &CancelToken::new()).unwrap();
            assert!(output.success());
            assert_eq!(output.stdout, "hello");
        }

        /// What an agent runs in its session finds the tools on the session's `PATH`.
        #[test]
        fn runs_with_the_sessions_path() {
            let dir = tempfile::tempdir().unwrap();
            let tool = dir.path().join("pnpm");
            std::fs::write(&tool, "#!/bin/sh\necho pnpm found\n").unwrap();
            let mut permissions = std::fs::metadata(&tool).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&tool, permissions).unwrap();
            let (service, sessions) = service("bruk.test");
            let lease = sessions.register(
                &ModuleId::from_static("bruk.test"),
                SessionEnvironment::new()
                    .with_path(format!("{}:/usr/bin:/bin", dir.path().display())),
            );
            let mut spec = ProcessSpec::new("/bin/sh");
            spec.args = vec!["-c".into(), "pnpm".into()];
            spec.env_mode = ProcessEnvMode::Session(lease.token().clone());
            let output = service.run(spec, &CancelToken::new()).unwrap();
            assert!(output.success(), "{output:?}");
            assert_eq!(output.stdout.trim(), "pnpm found");
        }

        #[test]
        fn an_isolation_setting_stripped_by_the_host_prevents_launch() {
            let (service, sessions) = service("bruk.test");
            let lease = sessions.register(
                &ModuleId::from_static("bruk.test"),
                SessionEnvironment::new().with_stripped("CODEX_HOME"),
            );
            let spec = ProcessSpec::new("/bin/true")
                .with_env_mode(ProcessEnvMode::Session(lease.token().clone()))
                .with_required_env("CODEX_HOME", "/private/dir");
            assert!(matches!(
                service.run(spec, &CancelToken::new()),
                Err(ProcessError::InvalidSpec { .. })
            ));
        }

        #[test]
        fn another_modules_token_is_refused() {
            let (service, sessions) = service("bruk.test");
            let lease = sessions.register(
                &ModuleId::from_static("bruk.other"),
                SessionEnvironment::new(),
            );
            let mut spec = ProcessSpec::new("/bin/true");
            spec.env_mode = ProcessEnvMode::Session(lease.token().clone());
            assert!(matches!(
                service.run(spec, &CancelToken::new()),
                Err(ProcessError::InvalidSpec { .. })
            ));
        }

        #[test]
        fn cancelling_stops_a_piped_process() {
            let (service, _) = service("bruk.test");
            let cancel = CancelToken::new();
            let mut spec = ProcessSpec::new("/bin/sh");
            spec.args = vec!["-c".into(), "echo ready; sleep 30".into()];
            let child = service.spawn_piped(spec, &cancel).unwrap();
            let stdout = child.take_stdout().unwrap();
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "ready");
            cancel.cancel();
            assert!(matches!(child.wait(), Err(ProcessError::Cancelled)));
        }

        #[test]
        fn timeouts_stop_the_process() {
            let (service, _) = service("bruk.test");
            // A second of the timeout lasts 10 ms, so the error counts none whole.
            let service = service.with_timeout_unit(Duration::from_millis(10));
            let mut spec = ProcessSpec::new("/bin/sleep").with_timeout_secs(1);
            spec.args = vec!["30".into()];
            assert!(matches!(
                service.run(spec, &CancelToken::new()),
                Err(ProcessError::TimedOut { after_secs: 0, .. })
            ));
        }
    }
}
