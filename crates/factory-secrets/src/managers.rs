//! External secret managers: generic Command Managers.
//!
//! Manager definitions live strictly in `AppPreferences` — never in repository files.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use factory_module_api::{CancelRegistration, CancelToken};
use factory_types::{ChildCommand, ChildError, ChildOutput};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroize;

use super::{
    CommandManagerConfig, ManagerId, SecretFailure, SecretsSettings, keychain_account_key,
    store::{SecretError, SecretStore},
};

/// Availability status of an external secret manager.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManagerStatus {
    Ready,
    Locked,
    NotInstalled,
    AuthFailed(String),
}

impl ManagerStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Ready => "Ready".to_owned(),
            Self::Locked => "Locked".to_owned(),
            Self::NotInstalled => "Not installed".to_owned(),
            Self::AuthFailed(msg) => {
                if msg.is_empty() {
                    "Authentication failed".to_owned()
                } else {
                    format!("Auth failed: {msg}")
                }
            }
        }
    }
}

/// Cooperative cancellation token. Clones share one state. [`CancellationToken::cancel`] wakes
/// a manager subprocess's run at once, which stops it with everything it started, and a lookup
/// waiting on another caller's manager call, which then returns.
#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: CancelToken,
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels the token and runs every hook [`CancellationToken::on_cancel`] registered, on this
    /// thread, once, after letting go of the token's own lock. Later calls do nothing.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }

    /// Runs `callback` the moment the token is cancelled, or right away if it already is, to wake
    /// whatever waits for the token.
    ///
    /// The hook stays registered while the returned [`CancelRegistration`] lives. Hooks run on
    /// the thread that cancels, so keep them short; one that wakes a wait locks the wait's mutex
    /// briefly before notifying, so the wait can't miss it between checking the token and
    /// starting to wait. Don't register a hook while holding a lock the hook takes: on a token
    /// that is already cancelled it runs before `on_cancel` returns.
    pub fn on_cancel<F>(&self, callback: F) -> CancelRegistration
    where
        F: FnOnce() + Send + 'static,
    {
        self.inner.on_cancel(callback)
    }
}

/// Trait implemented by external secret managers (generic Command Managers).
pub trait SecretManager: Send + Sync {
    fn id(&self) -> &ManagerId;
    fn status(&self, cancel: &CancellationToken) -> ManagerStatus;
    fn resolve(
        &self,
        refs: &[&str],
        cancel: &CancellationToken,
    ) -> BTreeMap<String, Result<SecretString, SecretFailure>>;
    fn validate_reference(&self, reference: &str) -> Result<(), String>;
}

// ---------------------------------------------------------------------------------------------
// Generic Command Manager
// ---------------------------------------------------------------------------------------------

const COMMAND_MANAGER_MAX_CONCURRENCY: usize = 4;

/// Built-in CLI command manager preset template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandManagerPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub suggested_auth_env: Option<&'static str>,
    pub reference_placeholder: &'static str,
    pub not_found_pattern: Option<&'static str>,
}

impl CommandManagerPreset {
    pub fn to_config(&self, id: ManagerId) -> CommandManagerConfig {
        CommandManagerConfig {
            id,
            name: self.name.to_owned(),
            program: self.program.to_owned(),
            args: self.args.iter().map(|s| (*s).to_owned()).collect(),
            timeout_secs: 30,
            auth_env: BTreeMap::new(),
            not_found_pattern: self.not_found_pattern.map(str::to_owned),
            enabled: true,
        }
    }
}

/// Built-in presets for popular CLI secret managers (§6).
pub const BUILT_IN_COMMAND_MANAGER_PRESETS: &[CommandManagerPreset] = &[
    CommandManagerPreset {
        id: "bws",
        name: "Bitwarden Secrets Manager",
        program: "bws",
        args: &["secret", "get", "--output", "raw", "--", "{ref}"],
        suggested_auth_env: Some("BWS_ACCESS_TOKEN"),
        reference_placeholder: "00000000-0000-0000-0000-000000000000",
        not_found_pattern: Some("not found"),
    },
    CommandManagerPreset {
        id: "vault",
        name: "HashiCorp Vault",
        program: "vault",
        args: &["kv", "get", "-field=value", "--", "{ref}"],
        suggested_auth_env: Some("VAULT_TOKEN"),
        reference_placeholder: "secret/app/linear",
        not_found_pattern: Some("No value found"),
    },
    CommandManagerPreset {
        id: "doppler",
        name: "Doppler",
        program: "doppler",
        args: &["secrets", "get", "--plain", "--", "{ref}"],
        suggested_auth_env: Some("DOPPLER_TOKEN"),
        reference_placeholder: "LINEAR_TOKEN",
        not_found_pattern: Some("Could not find"),
    },
    CommandManagerPreset {
        id: "pass",
        name: "pass (Unix password store)",
        program: "pass",
        args: &["show", "--", "{ref}"],
        suggested_auth_env: None,
        reference_placeholder: "work/linear-token",
        not_found_pattern: Some("is not in the password store"),
    },
    CommandManagerPreset {
        id: "aws",
        name: "AWS Secrets Manager",
        program: "aws",
        args: &[
            "secretsmanager",
            "get-secret-value",
            "--query",
            "SecretString",
            "--output",
            "text",
            "--secret-id",
            "{ref}",
        ],
        suggested_auth_env: None,
        reference_placeholder: "prod/linear/token",
        not_found_pattern: Some("ResourceNotFoundException"),
    },
    CommandManagerPreset {
        id: "gcp",
        name: "GCP Secret Manager",
        program: "gcloud",
        args: &[
            "secrets", "versions", "access", "latest", "--secret", "{ref}",
        ],
        suggested_auth_env: None,
        reference_placeholder: "linear-token",
        not_found_pattern: Some("NOT_FOUND"),
    },
];

/// Generic CLI secret manager executed directly via `Command::new` (never via shell).
pub struct CommandSecretManager {
    config: CommandManagerConfig,
    store: Arc<dyn SecretStore>,
    db_instance_id: String,
    #[cfg(test)]
    test_hooks: CommandTestHooks,
}

/// What tests change about a Command Manager's subprocess.
#[cfg(test)]
#[derive(Default)]
struct CommandTestHooks {
    /// In place of the configured timeout, which is whole seconds.
    timeout: Option<Duration>,
    /// Counts the timeout from when this is cancelled rather than from the start, so a test can
    /// let the subprocess get ready first.
    timeout_armed_by: Option<CancelToken>,
    /// In place of [`factory_types::child_process::DEFAULT_DRAIN_TIMEOUT`].
    drain_timeout: Option<Duration>,
}

#[cfg(test)]
impl CommandTestHooks {
    fn apply(&self, mut command: ChildCommand, timeout: Duration) -> (ChildCommand, Duration) {
        if let Some(drain_timeout) = self.drain_timeout {
            command = command.drain_timeout(drain_timeout);
        }
        if let Some(armed) = &self.timeout_armed_by {
            command = command.arm_timeout_on(armed);
        }
        (command, self.timeout.unwrap_or(timeout))
    }
}

/// How long a Command Manager's subprocess may run: its configured seconds, at least one.
fn command_timeout(timeout_secs: u64) -> Duration {
    Duration::from_secs(timeout_secs.max(1))
}

impl CommandSecretManager {
    pub fn new(
        config: CommandManagerConfig,
        store: Arc<dyn SecretStore>,
        db_instance_id: String,
    ) -> Self {
        Self {
            config,
            store,
            db_instance_id,
            #[cfg(test)]
            test_hooks: CommandTestHooks::default(),
        }
    }

    fn resolve_auth_env(&self) -> Result<Vec<(String, SecretString)>, SecretFailure> {
        let mut resolved = Vec::with_capacity(self.config.auth_env.len());
        for (env_name, secret_id) in &self.config.auth_env {
            let account_key = keychain_account_key(&self.db_instance_id, secret_id);
            match self.store.get(&account_key) {
                Ok(Some(val)) => resolved.push((env_name.clone(), val)),
                Ok(None) => {
                    return Err(SecretFailure::ManagerAuthFailed {
                        manager: self.config.id.clone(),
                        detail: format!("auth secret for {env_name} is missing from Keychain"),
                    });
                }
                Err(SecretError::Locked) => {
                    return Err(SecretFailure::ManagerLocked {
                        manager: self.config.id.clone(),
                        detail: "OS Keychain is locked".to_owned(),
                    });
                }
                Err(err) => {
                    return Err(SecretFailure::StoreUnavailable {
                        detail: err.to_string(),
                    });
                }
            }
        }
        Ok(resolved)
    }

    fn resolve_one(
        &self,
        reference: &str,
        auth_env: &[(String, SecretString)],
        cancel: &CancellationToken,
    ) -> Result<SecretString, SecretFailure> {
        self.validate_reference(reference)
            .map_err(|detail| SecretFailure::ReferenceNotFound {
                secret_id: String::new(),
                name: reference.to_owned(),
                manager: self.config.id.clone(),
                detail,
            })?;

        let cmd = ChildCommand::new(self.config.program.trim())
            .args(
                self.config
                    .args
                    .iter()
                    .map(|arg| arg.replace("{ref}", reference)),
            )
            .envs(
                auth_env
                    .iter()
                    .map(|(env_name, secret_val)| (env_name, secret_val.expose_secret())),
            );

        let timeout = command_timeout(self.config.timeout_secs);
        #[cfg(test)]
        let (cmd, timeout) = self.test_hooks.apply(cmd, timeout);
        let out = run_subprocess(
            cmd,
            timeout,
            cancel,
            &self.config.id,
            self.config.program.trim(),
        )?;

        if out.success {
            let mut raw = out.stdout;
            // Strip at most one trailing \r\n or \n.
            let stripped = raw
                .strip_suffix("\r\n")
                .or_else(|| raw.strip_suffix('\n'))
                .unwrap_or(&raw)
                .to_owned();
            raw.zeroize();
            return Ok(SecretString::from(stripped));
        }

        let first_line = out
            .stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("command exited with a non-zero status")
            .to_owned();
        if let Some(pattern) = self
            .config
            .not_found_pattern
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            && out
                .stderr
                .to_ascii_lowercase()
                .contains(&pattern.to_ascii_lowercase())
        {
            return Err(SecretFailure::ReferenceNotFound {
                secret_id: String::new(),
                name: reference.to_owned(),
                manager: self.config.id.clone(),
                detail: first_line,
            });
        }
        Err(SecretFailure::ManagerAuthFailed {
            manager: self.config.id.clone(),
            detail: first_line,
        })
    }
}

impl SecretManager for CommandSecretManager {
    fn id(&self) -> &ManagerId {
        &self.config.id
    }

    fn status(&self, _cancel: &CancellationToken) -> ManagerStatus {
        let program = self.config.program.trim();
        if program.is_empty() {
            return ManagerStatus::NotInstalled;
        }
        if !program_exists(program) {
            return ManagerStatus::NotInstalled;
        }
        match self.resolve_auth_env() {
            Ok(_) => ManagerStatus::Ready,
            Err(SecretFailure::ManagerLocked { .. }) => ManagerStatus::Locked,
            Err(err) => ManagerStatus::AuthFailed(err.short_message()),
        }
    }

    fn resolve(
        &self,
        refs: &[&str],
        cancel: &CancellationToken,
    ) -> BTreeMap<String, Result<SecretString, SecretFailure>> {
        let mut results = BTreeMap::new();
        if refs.is_empty() {
            return results;
        }
        if cancel.is_cancelled() {
            for r in refs {
                results.insert((*r).to_owned(), Err(SecretFailure::Cancelled));
            }
            return results;
        }
        let auth_env = match self.resolve_auth_env() {
            Ok(env) => env,
            Err(err) => {
                for r in refs {
                    results.insert((*r).to_owned(), Err(err.clone()));
                }
                return results;
            }
        };

        let mut unique: Vec<&str> = Vec::new();
        for &r in refs {
            if !unique.contains(&r) {
                unique.push(r);
            }
        }

        if unique.len() == 1 {
            let r = unique[0];
            results.insert(r.to_owned(), self.resolve_one(r, &auth_env, cancel));
            return results;
        }

        // Bounded parallel execution (up to 4 concurrent subprocesses).
        for chunk in unique.chunks(COMMAND_MANAGER_MAX_CONCURRENCY) {
            if cancel.is_cancelled() {
                for &r in chunk {
                    results.insert(r.to_owned(), Err(SecretFailure::Cancelled));
                }
                continue;
            }
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(chunk.len());
                for &r in chunk {
                    let auth_ref = &auth_env;
                    handles.push((
                        r,
                        scope.spawn(move || self.resolve_one(r, auth_ref, cancel)),
                    ));
                }
                for (r, handle) in handles {
                    let res = handle.join().unwrap_or_else(|_| {
                        Err(SecretFailure::ManagerAuthFailed {
                            manager: self.config.id.clone(),
                            detail: "manager worker panicked".to_owned(),
                        })
                    });
                    results.insert(r.to_owned(), res);
                }
            });
        }

        results
    }

    fn validate_reference(&self, reference: &str) -> Result<(), String> {
        if reference.trim().is_empty() {
            return Err("secret reference cannot be empty".to_owned());
        }
        if reference.contains('\r') || reference.contains('\n') || reference.contains('\0') {
            return Err(
                "secret reference cannot contain control characters or newlines".to_owned(),
            );
        }
        // Flag-injection protection: reject references starting with '-' unless `{ref}` comes after `--`.
        if reference.starts_with('-') && !self.config.ref_is_after_double_dash() {
            return Err(
                "secret reference cannot start with '-' unless the manager args place '--' before '{ref}'"
                    .to_owned(),
            );
        }
        Ok(())
    }
}

fn program_exists(program: &str) -> bool {
    if program.contains('/') {
        return factory_types::expand_tilde(program).is_file();
    }
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':').filter(|d| !d.is_empty()).any(|dir| {
        let candidate = std::path::Path::new(dir).join(program);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            candidate
                .metadata()
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        #[cfg(not(unix))]
        {
            candidate.is_file()
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Subprocess helper with timeout + cooperative cancellation
// ---------------------------------------------------------------------------------------------

struct SubprocessOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

/// `timeout` in whole seconds, rounded up, so a timeout shorter than a second never reads as 0.
fn whole_secs(timeout: Duration) -> u64 {
    timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0)
}

fn run_subprocess(
    command: ChildCommand,
    timeout: Duration,
    cancel: &CancellationToken,
    manager_id: &str,
    binary_name: &str,
) -> Result<SubprocessOutput, SecretFailure> {
    if cancel.is_cancelled() {
        return Err(SecretFailure::Cancelled);
    }

    // Its own process group, so a timeout or cancellation also stops whatever the manager
    // started, and reading its output stops shortly after it exits even if one of those still
    // holds the pipes open. Cancelling the token wakes the run to stop it.
    let started = std::time::Instant::now();
    let output = command.timeout(timeout).run_with_cancel(&cancel.inner);
    let program = std::path::Path::new(binary_name)
        .file_name()
        .and_then(|p| p.to_str())
        .filter(|_| {
            binary_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))
        })
        .unwrap_or("-");
    let exit = match &output {
        Ok(out) => out
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |code| code.to_string()),
        Err(ChildError::NotFound { .. }) => "not_found".to_owned(),
        Err(ChildError::Cancelled) => "cancelled".to_owned(),
        Err(ChildError::TimedOut { .. }) => "timeout".to_owned(),
        Err(ChildError::Spawn { .. }) => "spawn_failed".to_owned(),
        Err(_) => "wait_failed".to_owned(),
    };
    log::info!(target: "bruk::secrets", "secrets.manager.run manager={manager_id} program={program} exit={exit} ms={} timed_out={}",
        started.elapsed().as_millis(), matches!(output, Err(ChildError::TimedOut { .. })));
    let output = output.map_err(|err| match err {
        ChildError::NotFound { .. } => SecretFailure::ManagerNotInstalled {
            manager: manager_id.to_owned(),
            binary: binary_name.to_owned(),
        },
        ChildError::TimedOut { .. } => SecretFailure::TimedOut {
            manager: manager_id.to_owned(),
            timeout_secs: whole_secs(timeout),
        },
        ChildError::Cancelled => SecretFailure::Cancelled,
        ChildError::Spawn { source, .. } => SecretFailure::ManagerAuthFailed {
            manager: manager_id.to_owned(),
            detail: format!("failed to launch '{binary_name}': {source}"),
        },
        other => SecretFailure::ManagerAuthFailed {
            manager: manager_id.to_owned(),
            detail: format!("failed waiting on '{binary_name}': {other}"),
        },
    })?;
    let ChildOutput {
        status,
        stdout: mut stdout_bytes,
        stderr: stderr_bytes,
        output_incomplete,
    } = output;
    if output_incomplete {
        log::warn!(
            target: "bruk::secrets",
            "secrets.manager.output_incomplete manager={manager_id} reason=pipes_held_open_after_exit"
        );
    }

    let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
    stdout_bytes.zeroize();
    let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();

    Ok(SubprocessOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

// ---------------------------------------------------------------------------------------------
// ManagerRegistry
// ---------------------------------------------------------------------------------------------

/// Registry of active external secret managers constructed from local `SecretsSettings`.
pub struct ManagerRegistry {
    managers: BTreeMap<ManagerId, Arc<dyn SecretManager>>,
}

impl ManagerRegistry {
    pub fn from_settings(
        settings: &SecretsSettings,
        store: Arc<dyn SecretStore>,
        db_instance_id: &str,
    ) -> Self {
        let mut managers: BTreeMap<ManagerId, Arc<dyn SecretManager>> = BTreeMap::new();
        for cmd_cfg in &settings.command_managers {
            if cmd_cfg.enabled {
                managers.insert(
                    cmd_cfg.id.clone(),
                    Arc::new(CommandSecretManager::new(
                        cmd_cfg.clone(),
                        Arc::clone(&store),
                        db_instance_id.to_owned(),
                    )),
                );
            }
        }
        Self { managers }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn SecretManager>> {
        self.managers.get(id).cloned()
    }

    pub fn insert(&mut self, manager: Arc<dyn SecretManager>) {
        self.managers.insert(manager.id().clone(), manager);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::{fs, time::Instant};

    use tempfile::TempDir;

    use super::*;
    use crate::store::MemoryStore;

    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The most anything that should be prompt may take, generous for a loaded CI machine.
    #[cfg(unix)]
    const PROMPTLY: Duration = Duration::from_secs(5);

    /// Shell that writes `line` to `path` all at once: it is written next to it and moved into
    /// place.
    #[cfg(unix)]
    fn write_whole(line: &str, path: &std::path::Path) -> String {
        let path = path.display();
        format!("echo {line} > '{path}.tmp' && mv '{path}.tmp' '{path}'")
    }

    /// Waits for a script to write a line to `path` with [`write_whole`], and returns it.
    #[cfg(unix)]
    #[allow(
        clippy::disallowed_methods,
        reason = "a script writes the line, and nothing says when, so the test polls the file"
    )]
    fn read_line(path: &std::path::Path) -> String {
        let deadline = Instant::now() + PROMPTLY;
        loop {
            if let Ok(text) = fs::read_to_string(path)
                && let Some(line) = text.strip_suffix('\n')
            {
                return line.to_owned();
            }
            assert!(Instant::now() < deadline, "nothing in {}", path.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for a script to write a pid to `path`.
    #[cfg(unix)]
    fn read_pid(path: &std::path::Path) -> u32 {
        let line = read_line(path);
        line.trim()
            .parse()
            .unwrap_or_else(|_| panic!("{line:?} in {} isn't a pid", path.display()))
    }

    /// Whether process `pid` still exists: it does when `kill(pid, 0)` succeeds, or fails only
    /// for want of permission to signal it.
    #[cfg(unix)]
    fn alive(pid: u32) -> bool {
        let pid = libc::pid_t::try_from(pid).unwrap();
        // SAFETY: signal 0 sends nothing; `kill` only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    /// Whether `pid` is gone within `PROMPTLY`.
    #[cfg(unix)]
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
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// A process a test left running on purpose, killed when this is dropped, even by a failed
    /// assertion.
    #[cfg(unix)]
    struct Stray(u32);

    #[cfg(unix)]
    impl Drop for Stray {
        fn drop(&mut self) {
            let pid = libc::pid_t::try_from(self.0).unwrap();
            // SAFETY: plain syscall; the pid is the test's own stray process.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }

    /// A Command Manager whose program is a script running `body`.
    #[cfg(unix)]
    fn manager_running(temp: &TempDir, body: &str) -> CommandSecretManager {
        let script = write_script(temp.path(), "mgr", body);
        let cfg = CommandManagerConfig {
            id: "custom".to_owned(),
            name: "Custom".to_owned(),
            program: script.display().to_string(),
            args: vec!["get".to_owned(), "{ref}".to_owned()],
            timeout_secs: 30,
            auth_env: BTreeMap::new(),
            not_found_pattern: None,
            enabled: true,
        };
        CommandSecretManager::new(cfg, Arc::new(MemoryStore::new()), "db1".to_owned())
    }

    #[cfg(unix)]
    #[test]
    fn command_manager_rejects_flag_injection_and_respects_cancellation() {
        let temp = TempDir::new().unwrap();
        let ready = temp.path().join("ready");
        let mgr = manager_running(
            &temp,
            &format!("{}\nexec sleep 30", write_whole("ready", &ready)),
        );

        // Rejects leading '-' without '--'
        assert!(mgr.validate_reference("-evil-flag").is_err());

        // Cancellation kills the hung subprocess once it is running: nothing else would stop it
        // before the sleep ends.
        let cancel = CancellationToken::new();
        let canceller = {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                read_line(&ready);
                cancel.cancel();
            })
        };
        let res = mgr.resolve(&["valid-ref"], &cancel);
        canceller.join().unwrap();
        assert_eq!(
            res.get("valid-ref").unwrap().as_ref().unwrap_err(),
            &SecretFailure::Cancelled
        );
    }

    #[test]
    fn a_command_managers_timeout_is_at_least_a_second() {
        assert_eq!(command_timeout(0), Duration::from_secs(1));
        assert_eq!(command_timeout(1), Duration::from_secs(1));
        assert_eq!(command_timeout(30), Duration::from_secs(30));
    }

    #[test]
    fn a_timeout_reads_in_whole_seconds_rounded_up() {
        assert_eq!(whole_secs(Duration::from_millis(20)), 1);
        assert_eq!(whole_secs(Duration::from_secs(20)), 20);
        assert_eq!(whole_secs(Duration::from_millis(1_500)), 2);
    }

    /// A Command Manager running `body`, which leaves the pid of a `sleep` it starts in the
    /// background in `sleeper.pid` next to it.
    #[cfg(unix)]
    fn manager_with_sleeper(
        temp: &TempDir,
        body: &str,
    ) -> (CommandSecretManager, std::path::PathBuf) {
        let pid_file = temp.path().join("sleeper.pid");
        let mgr = manager_running(
            temp,
            &format!("sleep 30 &\n{}\n{body}", write_whole("$!", &pid_file)),
        );
        (mgr, pid_file)
    }

    #[cfg(unix)]
    #[test]
    fn a_lookup_returns_once_the_manager_exits_even_if_something_it_started_holds_its_output() {
        let temp = TempDir::new().unwrap();
        let (mut mgr, pid_file) = manager_with_sleeper(&temp, "printf 'tok_value\\n'");
        // Long enough for the value to be read on a busy machine: the output is read only this
        // long after the manager exits.
        mgr.test_hooks.drain_timeout = Some(Duration::from_millis(200));

        let res = mgr.resolve(&["valid-ref"], &CancellationToken::new());
        let sleeper = Stray(read_pid(&pid_file));

        assert!(
            alive(sleeper.0),
            "the lookup waited for what the manager left running to end"
        );
        assert_eq!(
            res.get("valid-ref")
                .unwrap()
                .as_ref()
                .unwrap()
                .expose_secret(),
            "tok_value"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_lookup_stops_everything_the_manager_started() {
        let temp = TempDir::new().unwrap();
        let (mgr, pid_file) = manager_with_sleeper(&temp, "wait");
        let cancel = CancellationToken::new();
        let canceller = {
            let cancel = cancel.clone();
            let pid_file = pid_file.clone();
            std::thread::spawn(move || {
                let sleeper = read_pid(&pid_file);
                cancel.cancel();
                sleeper
            })
        };

        let res = mgr.resolve(&["valid-ref"], &cancel);
        let sleeper = canceller.join().unwrap();

        assert_eq!(
            res.get("valid-ref").unwrap().as_ref().unwrap_err(),
            &SecretFailure::Cancelled
        );
        assert!(
            gone(sleeper),
            "the manager's background process outlived it"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_lookup_that_times_out_stops_everything_the_manager_started() {
        let temp = TempDir::new().unwrap();
        let (mut mgr, pid_file) = manager_with_sleeper(&temp, "wait");
        let armed = CancelToken::new();
        mgr.test_hooks.timeout = Some(Duration::from_millis(20));
        mgr.test_hooks.timeout_armed_by = Some(armed.clone());
        let arming = {
            let pid_file = pid_file.clone();
            std::thread::spawn(move || {
                let sleeper = read_pid(&pid_file);
                // Only now that everything the manager starts is there does its time start
                // running out.
                armed.cancel();
                sleeper
            })
        };

        let res = mgr.resolve(&["valid-ref"], &CancellationToken::new());
        let sleeper = arming.join().unwrap();

        assert_eq!(
            res.get("valid-ref").unwrap().as_ref().unwrap_err(),
            &SecretFailure::TimedOut {
                manager: "custom".to_owned(),
                timeout_secs: 1,
            }
        );
        assert!(
            gone(sleeper),
            "the manager's background process outlived it"
        );
    }
}
