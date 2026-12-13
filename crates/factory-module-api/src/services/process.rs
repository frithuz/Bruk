//! Starting processes through the host, so process groups, deadlines, Stop and app-quit cleanup
//! apply to everything a module runs.

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use super::SessionEnvToken;
use crate::CancelToken;

/// The variables a [`ProcessEnvMode::Minimal`] child gets from the host's own environment.
/// Everything else comes from [`ProcessSpec::env`].
pub const MINIMAL_ENV_VARS: &[&str] = &["PATH", "HOME", "LANG", "TMPDIR"];

/// Which environment the host gives a child process.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "token", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProcessEnvMode {
    /// [`MINIMAL_ENV_VARS`] plus [`ProcessSpec::env`], and no project variables or secrets. For
    /// installs, version probes, Node and pnpm.
    #[default]
    Minimal,
    /// The session's environment: the project's variables, its "Agent and steps" secrets and
    /// `SSH_AUTH_SOCK`, resolved and injected by the host, with Bruk's own credentials and the
    /// others no module should get (`GH_TOKEN`, 1Password tokens and the like) removed. The module
    /// never sees the values.
    Session(SessionEnvToken),
}

/// A process to start.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProcessSpec {
    /// A path, or a bare name looked up on the child's `PATH`.
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub current_dir: Option<PathBuf>,
    #[serde(default)]
    pub env_mode: ProcessEnvMode,
    /// Set on top of [`ProcessSpec::env_mode`]'s environment (`CODEX_HOME`, `GEMINI_HOME`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Explicit settings that must reach the child with their specified value. If host
    /// policy strips an isolation setting, fail before the process can use its defaults.
    #[serde(default)]
    pub required_env: Vec<String>,
    /// Removed from the final environment.
    #[serde(default)]
    pub env_remove: Vec<String>,
    /// Every variable starting with one of these is removed from the final environment, ignoring
    /// ASCII case (`npm_config_` also removes `NPM_CONFIG_REGISTRY`), as npm and pnpm read both.
    #[serde(default)]
    pub env_remove_prefixes: Vec<String>,
    /// Kept even when one of [`ProcessSpec::env_remove_prefixes`] matches, ignoring ASCII case
    /// (`PNPM_CONFIG_HOME` while every other `pnpm_config_` variable goes).
    /// [`ProcessSpec::env_remove`] still removes them.
    #[serde(default)]
    pub env_keep: Vec<String>,
    /// The process group is stopped after this long.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Written to the child's stdin by [`ProcessService::run`], which then closes it.
    #[serde(default)]
    pub stdin_bytes: Option<Vec<u8>>,
}

impl std::fmt::Debug for ProcessSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessSpec")
            .field("program", &super::diagnostic_id(&self.program_name()))
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

impl ProcessSpec {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            current_dir: None,
            env_mode: ProcessEnvMode::Minimal,
            env: BTreeMap::new(),
            required_env: Vec::new(),
            env_remove: Vec::new(),
            env_remove_prefixes: Vec::new(),
            env_keep: Vec::new(),
            timeout_secs: None,
            stdin_bytes: None,
        }
    }

    /// Sets one variable in [`ProcessSpec::env`].
    #[must_use]
    pub fn with_env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(name.into(), value.into());
        self
    }

    /// Sets an isolation variable that the process cannot safely start without.
    #[must_use]
    pub fn with_required_env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        self.required_env.push(name.clone());
        self.with_env(name, value)
    }

    /// Whether [`ProcessSpec::env_remove`] or [`ProcessSpec::env_remove_prefixes`] remove `name`
    /// (the prefixes sparing [`ProcessSpec::env_keep`]).
    pub fn removes_var(&self, name: &str) -> bool {
        self.env_remove.iter().any(|removed| removed == name)
            || (self.env_remove_prefixes.iter().any(|prefix| {
                name.len() >= prefix.len()
                    && name.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
            }) && !self
                .env_keep
                .iter()
                .any(|kept| kept.eq_ignore_ascii_case(name)))
    }

    /// The program's file name, for messages.
    pub fn program_name(&self) -> String {
        self.program
            .file_name()
            .unwrap_or(self.program.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

setters!(ProcessSpec {
    with_arg(args): push String;
    with_args(args): extend String;
    with_current_dir(current_dir): some PathBuf;
    with_env_mode(env_mode): exact ProcessEnvMode;
    with_env_remove(env_remove): push String;
    with_env_remove_prefix(env_remove_prefixes): push String;
    with_env_keep(env_keep): push String;
    with_timeout_secs(timeout_secs): some_exact u64;
    with_stdin_bytes(stdin_bytes): some Vec<u8>;
});

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProcessExit {
    /// The exit code, when it exited.
    #[serde(default)]
    pub code: Option<i32>,
    /// The signal that stopped it, when one did (Unix).
    #[serde(default)]
    pub signal: Option<i32>,
}

impl ProcessExit {
    pub fn exited(code: i32) -> Self {
        Self {
            code: Some(code),
            signal: None,
        }
    }

    pub fn killed(signal: i32) -> Self {
        Self {
            code: None,
            signal: Some(signal),
        }
    }

    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// What a [`ProcessService::run`] child printed, and how it ended. Output is decoded as UTF-8,
/// replacing invalid bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ProcessOutput {
    pub status: ProcessExit,
    pub stdout: String,
    pub stderr: String,
}

impl ProcessOutput {
    pub fn new(status: ProcessExit, stdout: impl Into<String>, stderr: impl Into<String>) -> Self {
        Self {
            status,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Exit code 0 with `stdout`.
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self::new(ProcessExit::exited(0), stdout, "")
    }

    /// Exit code `code` with `stderr`.
    pub fn failed(code: i32, stderr: impl Into<String>) -> Self {
        Self::new(ProcessExit::exited(code), "", stderr)
    }

    pub fn success(&self) -> bool {
        self.status.success()
    }
}

/// Why a process couldn't be run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProcessError {
    /// The module's capabilities don't cover the call.
    #[error("{reason}")]
    Denied { reason: String },
    #[error("`{program}` wasn't found")]
    NotFound { program: String },
    #[error("couldn't start `{program}`: {message}")]
    SpawnFailed { program: String, message: String },
    #[error("`{program}` didn't finish within {after_secs}s")]
    TimedOut { program: String, after_secs: u64 },
    #[error("cancelled")]
    Cancelled,
    /// The spec can't be run as given (an unknown [`SessionEnvToken`], say).
    #[error("{message}")]
    InvalidSpec { message: String },
    #[error("{message}")]
    Io { message: String },
}

/// A running child process with piped stdin, stdout and stderr, from
/// [`ProcessService::spawn_piped`]. Agent modules talk to their agent over these pipes.
///
/// Every method takes `&self`, so one thread can block in [`PipedProcess::wait`] while another
/// calls [`PipedProcess::terminate`]. Dropping the handle terminates the process group if it is
/// still running.
pub trait PipedProcess: Send + Sync {
    fn pid(&self) -> u32;

    /// The child's stdin, the first time it's asked for; `None` after that.
    fn take_stdin(&self) -> Option<Box<dyn Write + Send>>;

    /// The child's stdout, the first time it's asked for; `None` after that.
    fn take_stdout(&self) -> Option<Box<dyn Read + Send>>;

    /// The child's stderr, the first time it's asked for; `None` after that.
    fn take_stderr(&self) -> Option<Box<dyn Read + Send>>;

    /// Blocks until the process exits.
    fn wait(&self) -> Result<ProcessExit, ProcessError>;

    /// How the process ended, or `None` if it is still running.
    fn try_wait(&self) -> Result<Option<ProcessExit>, ProcessError>;

    /// Stops the process group: `SIGTERM`, then `SIGKILL` after a grace period.
    fn terminate(&self) -> Result<(), ProcessError>;
}

/// Starts processes for a module. Requires [`Capability::Process`](crate::Capability::Process).
///
/// Every child runs in its own process group, which the host stops when the
/// [`CancelToken`] is cancelled, when [`ProcessSpec::timeout_secs`] passes, and when Bruk quits.
pub trait ProcessService: Send + Sync {
    /// Runs a process to completion and captures its output.
    fn run(&self, spec: ProcessSpec, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError>;

    /// Starts a process and hands back its pipes.
    fn spawn_piped(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
    ) -> Result<Box<dyn PipedProcess>, ProcessError>;

    /// Like [`Self::spawn_piped`], with a diagnostic callback when the child exits, even
    /// between turns. The second argument is absent when the host lost the exit status.
    /// Hosts without exit observation can still run the process.
    fn spawn_piped_with_exit(
        &self,
        spec: ProcessSpec,
        cancel: &CancelToken,
        _report: Box<dyn FnOnce(u32, Option<ProcessExit>) + Send>,
    ) -> Result<Box<dyn PipedProcess>, ProcessError> {
        self.spawn_piped(spec, cancel)
    }

    /// The `PATH` of the user's login shell, which an app started from Finder doesn't inherit.
    /// The host asks the shell once and caches the answer. Requires
    /// [`Capability::Process`](crate::Capability::Process) with `allow_login_shell_path`.
    fn login_shell_path(&self) -> Result<Vec<PathBuf>, ProcessError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_omits_credentials_and_payloads() {
        let spec = ProcessSpec::new("/private/bin/agent")
            .with_arg("--password=hidden")
            .with_env("API_KEY", "sensitive")
            .with_stdin_bytes([201, 202, 203]);
        let shown = format!("{spec:?}");
        assert!(shown.contains("agent"));
        let malformed = ProcessSpec::new("/bin/tool --token=malformed-secret");
        assert!(!format!("{malformed:?}").contains("secret"));
        for hidden in [
            "private",
            "password",
            "hidden",
            "API_KEY",
            "sensitive",
            "201",
        ] {
            assert!(!shown.contains(hidden), "{shown}");
        }
    }

    #[test]
    fn prefixes_remove_variables_in_either_case() {
        let spec = ProcessSpec::new("pnpm")
            .with_env_remove("NODE_OPTIONS")
            .with_env_remove_prefix("npm_config_");
        assert!(spec.removes_var("NODE_OPTIONS"));
        assert!(spec.removes_var("npm_config_registry"));
        assert!(spec.removes_var("NPM_CONFIG_REGISTRY"));
        assert!(!spec.removes_var("npm_conf"));
        assert!(!spec.removes_var("node_options"));
    }

    #[test]
    fn kept_variables_survive_the_prefixes_but_not_an_exact_removal() {
        let spec = ProcessSpec::new("pnpm")
            .with_env_remove_prefix("pnpm_config_")
            .with_env_keep("PNPM_CONFIG_HOME");
        assert!(!spec.removes_var("PNPM_CONFIG_HOME"));
        assert!(!spec.removes_var("pnpm_config_home"));
        assert!(spec.removes_var("PNPM_CONFIG_STORE_DIR"));
        assert!(
            spec.with_env_remove("PNPM_CONFIG_HOME")
                .removes_var("PNPM_CONFIG_HOME")
        );
    }

    #[test]
    fn env_modes_serialize_with_the_token() {
        let session = ProcessEnvMode::Session(SessionEnvToken::new("run-7/step-2"));
        assert_eq!(
            serde_json::to_value(&session).unwrap(),
            serde_json::json!({ "mode": "session", "token": "run-7/step-2" })
        );
        assert_eq!(
            serde_json::to_value(ProcessEnvMode::Minimal).unwrap(),
            serde_json::json!({ "mode": "minimal" })
        );
    }

    #[test]
    fn program_name_is_the_file_name() {
        assert_eq!(
            ProcessSpec::new("/opt/node/bin/node").program_name(),
            "node"
        );
        assert_eq!(ProcessSpec::new("agy").program_name(), "agy");
    }
}
