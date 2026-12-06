//! External secret managers: built-in 1Password (`op`) and generic Command Managers.
//!
//! Manager definitions live strictly in `AppPreferences` — never in repository files.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use factory_module_api::{CancelRegistration, CancelToken};
use factory_types::{ChildCommand, ChildError, ChildOutput};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zeroize::Zeroize;

use super::{
    CommandManagerConfig, ManagerId, ONE_PASSWORD_MANAGER_ID, OnePasswordAuthMode,
    OnePasswordConfig, SecretFailure, SecretsSettings, keychain_account_key,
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

/// Trait implemented by external secret managers (1Password and generic Command Managers).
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
// 1Password (op CLI)
// ---------------------------------------------------------------------------------------------

const OP_SERVICE_ACCOUNT_TIMEOUT: Duration = Duration::from_secs(20);
const OP_DESKTOP_APP_TIMEOUT: Duration = Duration::from_secs(120);

/// Strictly validates a 1Password secret reference (`op://<vault>/<item>[/<section>]/<field>[?attribute=...]`).
///
/// Rejects `{{`, `}}`, `$`, `\r`, `\n`, `\0`, and empty path segments so `op inject` can never
/// expand `$OP_SERVICE_ACCOUNT_TOKEN` or host environment variables inside the template.
pub fn validate_op_reference(reference: &str) -> Result<(), String> {
    if reference.contains('\r') || reference.contains('\n') || reference.contains('\0') {
        return Err("1Password reference cannot contain control characters or newlines".to_owned());
    }
    if reference.contains("{{") || reference.contains("}}") {
        return Err("1Password reference cannot contain template braces '{{' or '}}'".to_owned());
    }
    if reference.contains('$') {
        return Err(
            "1Password reference cannot contain '$' (environment expansion is disallowed)"
                .to_owned(),
        );
    }
    let Some(rest) = reference.strip_prefix("op://") else {
        return Err("1Password reference must start with 'op://'".to_owned());
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let segments: Vec<&str> = path.split('/').collect();
    if !(segments.len() == 3 || segments.len() == 4) {
        return Err(
            "1Password reference must have format op://<vault>/<item>[/<section>]/<field>"
                .to_owned(),
        );
    }
    if segments.iter().any(|seg| seg.trim().is_empty()) {
        return Err("1Password reference cannot have empty path segments".to_owned());
    }
    if let Some(q) = query {
        if q.trim().is_empty() {
            return Err("1Password reference query after '?' cannot be empty".to_owned());
        }
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                return Err(format!(
                    "invalid query parameter '{pair}' in 1Password reference"
                ));
            };
            if k.trim().is_empty() || v.trim().is_empty() {
                return Err(format!(
                    "invalid query parameter '{pair}' in 1Password reference"
                ));
            }
        }
    }
    Ok(())
}

/// Built-in 1Password secret manager backed by the official `op` CLI.
pub struct OnePasswordManager {
    id: ManagerId,
    config: OnePasswordConfig,
    store: Arc<dyn SecretStore>,
    db_instance_id: String,
}

impl OnePasswordManager {
    pub fn new(
        config: OnePasswordConfig,
        store: Arc<dyn SecretStore>,
        db_instance_id: String,
    ) -> Self {
        Self {
            id: ONE_PASSWORD_MANAGER_ID.to_owned(),
            config,
            store,
            db_instance_id,
        }
    }

    fn binary(&self) -> &str {
        let trimmed = self.config.binary_path.trim();
        if trimmed.is_empty() { "op" } else { trimmed }
    }

    fn timeout(&self) -> Duration {
        match self.config.auth_mode {
            OnePasswordAuthMode::ServiceAccount => OP_SERVICE_ACCOUNT_TIMEOUT,
            OnePasswordAuthMode::DesktopApp => OP_DESKTOP_APP_TIMEOUT,
        }
    }

    fn build_op_command(&self, args: &[&str]) -> Result<ChildCommand, SecretFailure> {
        let cmd = ChildCommand::new(self.binary());

        match self.config.auth_mode {
            OnePasswordAuthMode::ServiceAccount => {
                // NEVER pass --account in Service Account mode.
                let cmd = cmd
                    .env_remove("OP_CONNECT_HOST")
                    .env_remove("OP_CONNECT_TOKEN")
                    .env_remove("OP_ACCOUNT")
                    .env_remove_prefix("OP_SESSION_");
                let secret_id = self
                    .config
                    .service_account_secret_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| SecretFailure::ManagerAuthFailed {
                        manager: self.id.clone(),
                        detail: "1Password service-account token is not configured".to_owned(),
                    })?;
                let account_key = keychain_account_key(&self.db_instance_id, secret_id);
                let token = match self.store.get(&account_key) {
                    Ok(Some(tok)) => tok,
                    Ok(None) => {
                        return Err(SecretFailure::ManagerAuthFailed {
                            manager: self.id.clone(),
                            detail: "1Password service-account token is missing from Keychain"
                                .to_owned(),
                        });
                    }
                    Err(SecretError::Locked) => {
                        return Err(SecretFailure::ManagerLocked {
                            manager: self.id.clone(),
                            detail: "OS Keychain is locked".to_owned(),
                        });
                    }
                    Err(err) => {
                        return Err(SecretFailure::StoreUnavailable {
                            detail: err.to_string(),
                        });
                    }
                };
                Ok(cmd
                    .env("OP_SERVICE_ACCOUNT_TOKEN", token.expose_secret())
                    .args(args))
            }
            OnePasswordAuthMode::DesktopApp => {
                let mut cmd = cmd
                    .env_remove("OP_SERVICE_ACCOUNT_TOKEN")
                    .env_remove("OP_CONNECT_HOST")
                    .env_remove("OP_CONNECT_TOKEN");
                let account = self.config.desktop_account.trim();
                if !account.is_empty() {
                    cmd = cmd.args(["--account", account]);
                }
                Ok(cmd.args(args))
            }
        }
    }

    /// Tests a single `op://` reference via `op read`, verifying it resolves to a non-empty value
    /// and immediately zeroizing the buffer without returning the secret.
    pub fn test_reference(
        &self,
        reference: &str,
        cancel: &CancellationToken,
    ) -> Result<(), SecretFailure> {
        validate_op_reference(reference).map_err(|detail| SecretFailure::ReferenceNotFound {
            secret_id: String::new(),
            name: reference.to_owned(),
            manager: self.id.clone(),
            detail,
        })?;
        let secret = self.read_single(reference, cancel)?;
        if secret.expose_secret().trim().is_empty() {
            return Err(SecretFailure::ReferenceNotFound {
                secret_id: String::new(),
                name: reference.to_owned(),
                manager: self.id.clone(),
                detail: "1Password field is empty".to_owned(),
            });
        }
        drop(secret);
        Ok(())
    }

    fn read_single(
        &self,
        reference: &str,
        cancel: &CancellationToken,
    ) -> Result<SecretString, SecretFailure> {
        let cmd = self.build_op_command(&["read", "--no-newline", reference])?;
        let out = run_subprocess(cmd, self.timeout(), cancel, &self.id, self.binary())?;
        if out.success {
            let mut text = out.stdout;
            let secret = SecretString::from(text.clone());
            text.zeroize();
            return Ok(secret);
        }
        Err(classify_op_stderr(&self.id, &out.stderr, Some(reference)))
    }
}

impl SecretManager for OnePasswordManager {
    fn id(&self) -> &ManagerId {
        &self.id
    }

    fn status(&self, cancel: &CancellationToken) -> ManagerStatus {
        let cmd = match self.build_op_command(&["whoami", "--format=json"]) {
            Ok(cmd) => cmd,
            Err(SecretFailure::ManagerAuthFailed { detail, .. }) => {
                return ManagerStatus::AuthFailed(detail);
            }
            Err(SecretFailure::ManagerLocked { .. }) => return ManagerStatus::Locked,
            Err(err) => return ManagerStatus::AuthFailed(err.short_message()),
        };
        match run_subprocess(cmd, self.timeout(), cancel, &self.id, self.binary()) {
            Ok(out) if out.success => {
                log::info!("secrets.manager.status manager={} status=ready", self.id);
                ManagerStatus::Ready
            }
            Ok(out) => {
                let status = match classify_op_stderr(&self.id, &out.stderr, None) {
                    SecretFailure::ManagerLocked { .. } => ManagerStatus::Locked,
                    SecretFailure::ManagerNotInstalled { .. } => ManagerStatus::NotInstalled,
                    SecretFailure::ManagerAuthFailed { detail, .. } => {
                        ManagerStatus::AuthFailed(detail)
                    }
                    other => ManagerStatus::AuthFailed(other.short_message()),
                };
                log::warn!(
                    "secrets.manager.status manager={} status={status:?}",
                    self.id
                );
                status
            }
            Err(SecretFailure::ManagerNotInstalled { .. }) => {
                log::warn!(
                    "secrets.manager.status manager={} status=NotInstalled",
                    self.id
                );
                ManagerStatus::NotInstalled
            }
            Err(SecretFailure::ManagerLocked { .. }) => {
                log::warn!("secrets.manager.status manager={} status=Locked", self.id);
                ManagerStatus::Locked
            }
            Err(other) => {
                let msg = other.short_message();
                log::warn!(
                    "secrets.manager.status manager={} status=AuthFailed err={msg}",
                    self.id
                );
                ManagerStatus::AuthFailed(msg)
            }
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

        // Validate all references up front.
        let mut valid_refs: Vec<&str> = Vec::new();
        for &r in refs {
            match validate_op_reference(r) {
                Ok(()) => {
                    if !valid_refs.contains(&r) {
                        valid_refs.push(r);
                    }
                }
                Err(detail) => {
                    results.insert(
                        r.to_owned(),
                        Err(SecretFailure::ReferenceNotFound {
                            secret_id: String::new(),
                            name: r.to_owned(),
                            manager: self.id.clone(),
                            detail,
                        }),
                    );
                }
            }
        }
        if valid_refs.is_empty() {
            return results;
        }

        // Build inline random 128-bit hex sentinel framing (no structural newlines).
        let start_sentinel = format!("__BRUK_S_{}__", Uuid::new_v4().as_simple());
        let sep_sentinel = format!("__BRUK_P_{}__", Uuid::new_v4().as_simple());
        let end_sentinel = format!("__BRUK_E_{}__", Uuid::new_v4().as_simple());

        let mut template = String::new();
        template.push_str(&start_sentinel);
        for (idx, r) in valid_refs.iter().enumerate() {
            if idx > 0 {
                template.push_str(&sep_sentinel);
            }
            template.push_str("{{ ");
            template.push_str(r);
            template.push_str(" }}");
        }
        template.push_str(&end_sentinel);

        let cmd = match self.build_op_command(&["inject"]) {
            Ok(cmd) => cmd,
            Err(err) => {
                for r in valid_refs {
                    results.insert(r.to_owned(), Err(err.clone()));
                }
                return results;
            }
        };

        let out = match run_subprocess(
            cmd.stdin_bytes(template.as_bytes()),
            self.timeout(),
            cancel,
            &self.id,
            self.binary(),
        ) {
            Ok(out) => out,
            Err(err) => {
                for r in valid_refs {
                    results.insert(r.to_owned(), Err(err.clone()));
                }
                return results;
            }
        };

        if out.success {
            let mut raw = out.stdout;
            match parse_inline_sentinels(
                &raw,
                &start_sentinel,
                &sep_sentinel,
                &end_sentinel,
                valid_refs.len(),
            ) {
                Ok(values) => {
                    for (r, val) in valid_refs.iter().zip(values) {
                        results.insert((*r).to_owned(), Ok(val));
                    }
                    raw.zeroize();
                    return results;
                }
                Err(detail) => {
                    raw.zeroize();
                    let err = SecretFailure::ManagerAuthFailed {
                        manager: self.id.clone(),
                        detail,
                    };
                    for r in valid_refs {
                        results.insert(r.to_owned(), Err(err.clone()));
                    }
                    return results;
                }
            }
        }

        // Smart error handling: inspect stderr FIRST to prevent prompt or rate-limit storms.
        let classified = classify_op_stderr(&self.id, &out.stderr, None);
        let is_not_found = matches!(classified, SecretFailure::ReferenceNotFound { .. });

        if !is_not_found || valid_refs.len() == 1 {
            let final_err = if is_not_found && valid_refs.len() == 1 {
                classify_op_stderr(&self.id, &out.stderr, Some(valid_refs[0]))
            } else {
                classified
            };
            for r in valid_refs {
                results.insert(r.to_owned(), Err(final_err.clone()));
            }
            return results;
        }

        // Only when stderr indicates a missing vault/item/field with multiple refs:
        // probe individually so valid refs succeed, stopping immediately on auth/lock/rate-limit/cancel.
        for (idx, r) in valid_refs.iter().enumerate() {
            if cancel.is_cancelled() {
                for remaining in &valid_refs[idx..] {
                    results.insert((*remaining).to_owned(), Err(SecretFailure::Cancelled));
                }
                break;
            }
            match self.read_single(r, cancel) {
                Ok(secret) => {
                    results.insert((*r).to_owned(), Ok(secret));
                }
                Err(err) => {
                    let abort_batch = matches!(
                        err,
                        SecretFailure::ManagerAuthFailed { .. }
                            | SecretFailure::ManagerLocked { .. }
                            | SecretFailure::ManagerNotInstalled { .. }
                            | SecretFailure::TimedOut { .. }
                            | SecretFailure::Cancelled
                    );
                    results.insert((*r).to_owned(), Err(err.clone()));
                    if abort_batch {
                        for remaining in &valid_refs[idx + 1..] {
                            results.insert((*remaining).to_owned(), Err(err.clone()));
                        }
                        break;
                    }
                }
            }
        }

        results
    }

    fn validate_reference(&self, reference: &str) -> Result<(), String> {
        validate_op_reference(reference)
    }
}

/// Extracts `expected_count` secret slices framed by inline sentinels (tolerating any trailing
/// newline `op inject` appends after `end_sentinel`).
pub fn parse_inline_sentinels(
    raw: &str,
    start_sentinel: &str,
    sep_sentinel: &str,
    end_sentinel: &str,
    expected_count: usize,
) -> Result<Vec<SecretString>, String> {
    let trimmed_end = raw.trim_end_matches(['\r', '\n']);
    let Some(after_start) = trimmed_end.strip_prefix(start_sentinel) else {
        return Err("unexpected op inject output: missing start sentinel".to_owned());
    };
    let Some(body) = after_start.strip_suffix(end_sentinel) else {
        return Err("unexpected op inject output: missing end sentinel".to_owned());
    };
    let parts: Vec<&str> = if expected_count == 1 {
        vec![body]
    } else {
        body.split(sep_sentinel).collect()
    };
    if parts.len() != expected_count {
        return Err(format!(
            "unexpected op inject output: expected {expected_count} values, got {}",
            parts.len()
        ));
    }
    Ok(parts
        .into_iter()
        .map(|slice| SecretString::from(slice.to_owned()))
        .collect())
}

fn classify_op_stderr(manager_id: &str, stderr: &str, single_ref: Option<&str>) -> SecretFailure {
    let first_line = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("op exited with a non-zero status")
        .to_owned();
    let lower = stderr.to_ascii_lowercase();

    // Not-found first: `op` quotes the vault, item or field name the user chose, and a name
    // such as "Blocked", "Service Account Keys" or "Stripe 401" would otherwise match the
    // rate-limit, auth or locked keywords below and send the user to fix the wrong thing.
    if lower.contains("isn't a vault")
        || lower.contains("isn't an item")
        || lower.contains("isn't a field")
        || lower.contains("does not have a field")
        || lower.contains("could not find")
        || lower.contains("not found")
        || lower.contains("no item")
        || lower.contains("404")
    {
        return SecretFailure::ReferenceNotFound {
            secret_id: String::new(),
            name: single_ref.unwrap_or("").to_owned(),
            manager: manager_id.to_owned(),
            detail: first_line,
        };
    }

    if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests")
    {
        return SecretFailure::ManagerAuthFailed {
            manager: manager_id.to_owned(),
            detail: format!("1Password rate limit reached: {first_line}"),
        };
    }
    if lower.contains("401")
        || lower.contains("invalid token")
        || lower.contains("unauthorized")
        || lower.contains("service account")
        || lower.contains("authentication failed")
        || lower.contains("invalid credentials")
    {
        return SecretFailure::ManagerAuthFailed {
            manager: manager_id.to_owned(),
            detail: first_line,
        };
    }
    if lower.contains("not currently signed in")
        || lower.contains("locked")
        || lower.contains("canceled")
        || lower.contains("cancelled")
        || lower.contains("touch id")
        || lower.contains("app integration")
        || lower.contains("sign in")
        || lower.contains("authorization prompt")
    {
        return SecretFailure::ManagerLocked {
            manager: manager_id.to_owned(),
            detail: first_line,
        };
    }

    SecretFailure::ManagerAuthFailed {
        manager: manager_id.to_owned(),
        detail: first_line,
    }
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
    let output = command
        .timeout(timeout)
        .run_with_cancel(&cancel.inner)
        .map_err(|err| match err {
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
        if settings.one_password.enabled {
            managers.insert(
                ONE_PASSWORD_MANAGER_ID.to_owned(),
                Arc::new(OnePasswordManager::new(
                    settings.one_password.clone(),
                    Arc::clone(&store),
                    db_instance_id.to_owned(),
                )),
            );
        }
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

    #[test]
    fn validates_op_references_strictly() {
        assert!(validate_op_reference("op://Eng/Linear/token").is_ok());
        assert!(validate_op_reference("op://Eng/Linear/API/token").is_ok());
        assert!(validate_op_reference("op://Eng/Linear/token?attribute=otp").is_ok());

        // Rejects $ expansion, template braces, control chars, bad segment counts
        assert!(validate_op_reference("op://Eng/Linear/$OP_SERVICE_ACCOUNT_TOKEN").is_err());
        assert!(validate_op_reference("op://Eng/Linear/tok}}en").is_err());
        assert!(validate_op_reference("op://Eng/Linear/tok{{en").is_err());
        assert!(validate_op_reference("op://Eng/Linear/tok\nen").is_err());
        assert!(validate_op_reference("op://Eng/Linear").is_err());
        assert!(validate_op_reference("op://Eng//token").is_err());
        assert!(validate_op_reference("https://example.com").is_err());
    }

    #[test]
    fn inline_sentinel_parser_handles_multiline_and_trailing_newline() {
        let raw = "__S__line1\nline2__P__second-value__E__\n";
        let out = parse_inline_sentinels(raw, "__S__", "__P__", "__E__", 2).unwrap();
        assert_eq!(out[0].expose_secret(), "line1\nline2");
        assert_eq!(out[1].expose_secret(), "second-value");
    }

    #[cfg(unix)]
    #[test]
    fn op_not_found_errors_win_over_names_that_look_like_auth_or_lock_errors() {
        let not_found = [
            r#"[ERROR] 2026/11/30 14:02:11 "Blocked" isn't a vault in this account. Specify the vault with its ID or name."#,
            r#"[ERROR] 2026/11/30 14:02:11 "Service Account Keys" isn't an item in the "Eng" vault. Specify the item with its UUID, name, or domain."#,
            r#"[ERROR] 2026/11/30 14:02:11 "Stripe 401" isn't an item in the "Rate 429" vault."#,
            r#"[ERROR] 2026/11/30 14:02:11 item "Sign in token" does not have a field "Unauthorized""#,
            "[ERROR] 2026/11/30 14:02:11 could not find item Locked Box in vault Eng",
        ];
        for stderr in not_found {
            match classify_op_stderr("op", stderr, Some("op://Eng/Item/field")) {
                SecretFailure::ReferenceNotFound {
                    name,
                    manager,
                    detail,
                    ..
                } => {
                    assert_eq!(name, "op://Eng/Item/field");
                    assert_eq!(manager, "op");
                    assert_eq!(detail, stderr);
                }
                other => panic!("{stderr:?} classified as {other:?}"),
            }
        }

        // Without a not-found message, the other groups still classify as before.
        assert!(matches!(
            classify_op_stderr("op", "[ERROR] (429) Too Many Requests", None),
            SecretFailure::ManagerAuthFailed { detail, .. } if detail.starts_with("1Password rate limit reached")
        ));
        assert!(matches!(
            classify_op_stderr("op", "[ERROR] (401) Unauthorized: invalid service account token", None),
            SecretFailure::ManagerAuthFailed { detail, .. } if !detail.contains("rate limit")
        ));
        assert!(matches!(
            classify_op_stderr(
                "op",
                "[ERROR] You are not currently signed in. Please run `op signin --help`",
                None
            ),
            SecretFailure::ManagerLocked { .. }
        ));
    }

    fn write_script(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn one_password_service_account_sanitizes_env_and_omits_account_flag() {
        let temp = TempDir::new().unwrap();
        let log_file = temp.path().join("op.log");
        let fake_op = write_script(
            temp.path(),
            "op",
            &format!(
                r#"echo "ARGS:$*" >> "{log}"
echo "TOKEN:$OP_SERVICE_ACCOUNT_TOKEN" >> "{log}"
echo "CONNECT:$OP_CONNECT_HOST:$OP_CONNECT_TOKEN" >> "{log}"
echo "ACCT:$OP_ACCOUNT" >> "{log}"
if [ "$1" = "inject" ]; then
  sed 's/{{{{ op:\/\/Eng\/Linear\/token }}}}/lin_tok_1234567890/g; s/{{{{ op:\/\/Eng\/Stripe\/key }}}}/sk_live_9876543210/g'
  printf '\n'
fi"#,
                log = log_file.display()
            ),
        );

        let store = Arc::new(MemoryStore::new());
        store
            .set(
                "db1:sa-id",
                "1Password SA",
                &SecretString::from("ops_secret_token_abc".to_owned()),
            )
            .unwrap();

        let mgr = OnePasswordManager::new(
            OnePasswordConfig {
                enabled: true,
                binary_path: fake_op.display().to_string(),
                auth_mode: OnePasswordAuthMode::ServiceAccount,
                desktop_account: "should-never-be-passed".to_owned(),
                service_account_secret_id: Some("sa-id".to_owned()),
            },
            store,
            "db1".to_owned(),
        );

        let res = mgr.resolve(
            &["op://Eng/Linear/token", "op://Eng/Stripe/key"],
            &CancellationToken::new(),
        );
        assert_eq!(
            res.get("op://Eng/Linear/token")
                .unwrap()
                .as_ref()
                .unwrap()
                .expose_secret(),
            "lin_tok_1234567890"
        );
        assert_eq!(
            res.get("op://Eng/Stripe/key")
                .unwrap()
                .as_ref()
                .unwrap()
                .expose_secret(),
            "sk_live_9876543210"
        );

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("ARGS:inject"), "log: {log}");
        assert!(
            !log.contains("--account"),
            "must never pass --account: {log}"
        );
        assert!(log.contains("TOKEN:ops_secret_token_abc"));
        assert!(log.contains("CONNECT::"));
        assert!(log.contains("ACCT:\n"));
    }

    #[cfg(unix)]
    #[test]
    fn one_password_does_not_storm_op_read_on_401_429_or_locked() {
        let temp = TempDir::new().unwrap();
        let count_file = temp.path().join("calls.txt");
        let fake_op = write_script(
            temp.path(),
            "op",
            &format!(
                r#"echo "call:$1" >> "{count}"
echo "[ERROR] 429 Too Many Requests: rate limit exceeded" >&2
exit 1"#,
                count = count_file.display()
            ),
        );

        let store = Arc::new(MemoryStore::new());
        store
            .set(
                "db1:sa-id",
                "1Password SA",
                &SecretString::from("ops_tok".to_owned()),
            )
            .unwrap();

        let mgr = OnePasswordManager::new(
            OnePasswordConfig {
                enabled: true,
                binary_path: fake_op.display().to_string(),
                auth_mode: OnePasswordAuthMode::ServiceAccount,
                desktop_account: String::new(),
                service_account_secret_id: Some("sa-id".to_owned()),
            },
            store,
            "db1".to_owned(),
        );

        let res = mgr.resolve(
            &["op://Eng/A/tok", "op://Eng/B/tok", "op://Eng/C/tok"],
            &CancellationToken::new(),
        );
        assert_eq!(res.len(), 3);
        for v in res.values() {
            assert!(matches!(v, Err(SecretFailure::ManagerAuthFailed { .. })));
        }
        let calls = fs::read_to_string(&count_file).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "expected exactly 1 op inject call, got:\n{calls}"
        );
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
