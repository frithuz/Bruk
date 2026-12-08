//! Local secret storage, scoping, resolution, external secret managers, redaction, and migration.
//!
//! Names (e.g. `${LINEAR_TOKEN}`) are the repository contract; bindings to OS keychains or
//! external managers live strictly in local user state and never enter git.

pub mod expiry;
pub mod handled;
pub mod managers;
pub mod redactor;
pub mod resolver;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};

use factory_types::ProjectId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use chrono::NaiveDate;
pub use expiry::{
    EXPIRES_SOON_DAYS, ExpiryState, expiry_date_input, format_expiry_date, local_today,
    parse_expiry_date,
};
pub use handled::HandledSecrets;
pub use managers::{
    BUILT_IN_COMMAND_MANAGER_PRESETS, CancellationToken, CommandManagerPreset,
    CommandSecretManager, ManagerRegistry, ManagerStatus, OnePasswordManager, SecretManager,
    validate_op_reference,
};
pub use redactor::{Redactable, SecretRedactor, StreamingRedactor};
pub use resolver::{
    ChatSecretsCache, ResolvedSecrets, ResolvedValue, RunSecretsCache, SecretResolver,
    SecretsCache, SecretsMetadataSnapshot, ValueOrigin,
};
#[cfg(target_os = "macos")]
pub use store::MacOsKeychainStore;
pub use store::{
    BRUK_KEYCHAIN_SERVICE, MemoryStore, SecretError, SecretStore, StoreStatus, default_secret_store,
};

pub use factory_types::{
    CredentialKind, EnvScope, Exposure, InternalPurpose, ManagerId, ONE_PASSWORD_MANAGER_ID,
    SecretFailure, SecretFix, SecretId, SecretKind, SecretProblem, SecretSource, SecretState,
    Sharing,
};

/// Generates a new random UUID v4 [`SecretId`].
pub fn new_secret_id() -> SecretId {
    Uuid::new_v4().to_string()
}

/// Generates a new random UUID v4 [`ManagerId`].
pub fn new_manager_id() -> ManagerId {
    Uuid::new_v4().to_string()
}

/// Generates a new random UUID v4 database instance identifier for Keychain namespacing.
pub fn new_db_instance_id() -> String {
    Uuid::new_v4().to_string()
}

/// Formats the Keychain account key `<db_instance_id>:<secret_id>`.
pub fn keychain_account_key(db_instance_id: &str, secret_id: &str) -> String {
    format!("{db_instance_id}:{secret_id}")
}

/// Formats the human-readable Keychain `kSecAttrLabel` for a secret record.
pub fn keychain_item_label(record: &SecretRecord, project_name: Option<&str>) -> String {
    match &record.kind {
        SecretKind::Env {
            scope: EnvScope::App { .. },
            ..
        } => format!("Bruk: {} (App)", record.name),
        SecretKind::Env {
            scope: EnvScope::Project(_),
            ..
        } => match project_name.filter(|s| !s.trim().is_empty()) {
            Some(proj) => format!("Bruk: {} ({proj})", record.name),
            None => format!("Bruk: {}", record.name),
        },
        SecretKind::Internal { purpose } => match purpose {
            InternalPurpose::Credential { credential } => {
                format!("Bruk: {} — {}", credential.label(), record.name)
            }
            InternalPurpose::ManagerAuth { .. } => format!("Bruk: Manager Auth — {}", record.name),
            InternalPurpose::ProviderSpawnEnv => format!("Bruk: Provider Env — {}", record.name),
        },
    }
}

/// Persisted metadata for one secret stored in `bruk.db` (never contains secret values).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRecord {
    pub id: SecretId,
    /// Validated env name for `Env` secrets; human display label for `Internal` secrets.
    pub name: String,
    pub kind: SecretKind,
    pub source: SecretSource,
    pub state: SecretState,
    #[serde(default)]
    pub description: String,
    /// `"…<last4>"` ONLY for Keychain values with char len >= 12; `None` otherwise.
    #[serde(default)]
    pub preview: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub last_used_at: Option<i64>,
    /// The day its value stops working, as people recorded it: it counts as expired from the
    /// start of that day, local time. Kept with the rest of the record, never in the Keychain.
    #[serde(
        default,
        with = "expiry::serde_date",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_on: Option<NaiveDate>,
}

impl SecretRecord {
    /// Constructs a new Keychain-backed `SecretRecord` with a fresh UUID.
    pub fn new_keychain(name: impl Into<String>, kind: SecretKind, now: i64) -> Self {
        Self {
            id: new_secret_id(),
            name: name.into(),
            kind,
            source: SecretSource::Keychain,
            state: SecretState::Ready,
            description: String::new(),
            preview: None,
            created_at: now,
            updated_at: now,
            last_used_at: None,
            expires_on: None,
        }
    }

    /// Constructs a new external-manager-backed `SecretRecord` with a fresh UUID.
    pub fn new_manager_ref(
        name: impl Into<String>,
        kind: SecretKind,
        manager: impl Into<ManagerId>,
        reference: impl Into<String>,
        now: i64,
    ) -> Self {
        Self {
            id: new_secret_id(),
            name: name.into(),
            kind,
            source: SecretSource::Manager {
                manager: manager.into(),
                reference: reference.into(),
            },
            state: SecretState::Ready,
            description: String::new(),
            preview: None,
            created_at: now,
            updated_at: now,
            last_used_at: None,
            expires_on: None,
        }
    }

    /// The same record with `expires_on` as its expiry date.
    pub fn with_expiry(mut self, expires_on: Option<NaiveDate>) -> Self {
        self.expires_on = expires_on;
        self
    }

    /// Where this secret stands against its expiry date on `today`.
    pub fn expiry_state(&self, today: NaiveDate) -> ExpiryState {
        ExpiryState::of(self.expires_on, today)
    }

    /// Returns the masked display preview (`"…a1b2"` when available, else `"••••••••"`).
    pub fn display_preview(&self) -> String {
        match &self.source {
            SecretSource::Keychain => match self.state {
                SecretState::NeedsValue => "Needs value".to_owned(),
                SecretState::Ready => self
                    .preview
                    .clone()
                    .unwrap_or_else(|| "••••••••".to_owned()),
            },
            SecretSource::Manager { reference, .. } => reference.clone(),
        }
    }

    /// Returns the `ProjectId` if this is a Project-scoped Env secret, else `None`.
    pub fn project_id(&self) -> Option<ProjectId> {
        match &self.kind {
            SecretKind::Env {
                scope: EnvScope::Project(pid),
                ..
            } => Some(*pid),
            _ => None,
        }
    }

    /// Whether this is an App-scoped Env secret.
    pub fn is_app_env(&self) -> bool {
        matches!(
            self.kind,
            SecretKind::Env {
                scope: EnvScope::App { .. },
                ..
            }
        )
    }

    /// Who gets this secret, when it's an Env secret.
    pub fn env_exposure(&self) -> Option<Exposure> {
        match self.kind {
            SecretKind::Env { exposure, .. } => Some(exposure),
            SecretKind::Internal { .. } => None,
        }
    }

    /// Whether this is an Env secret saved as "MCP servers only", which Bruk no longer delivers.
    pub fn is_not_delivered(&self) -> bool {
        self.env_exposure() == Some(Exposure::RemovedMcpOnly)
    }

    /// Whether this is a sealed Internal credential.
    pub fn is_internal(&self) -> bool {
        matches!(self.kind, SecretKind::Internal { .. })
    }

    /// The kind of credential this is, when it's one people added in Settings › Secrets.
    pub fn credential_kind(&self) -> Option<CredentialKind> {
        match self.kind {
            SecretKind::Internal {
                purpose: InternalPurpose::Credential { credential },
            } => Some(credential),
            _ => None,
        }
    }

    /// Whether this is a credential of the GitHub token kind, which a project can sign in with.
    pub fn is_github_token(&self) -> bool {
        self.credential_kind() == Some(CredentialKind::GitHubToken)
    }

    /// Whether people can pick this secret for a module's settings (a secret picker field): an
    /// "Agent and steps" Env secret, or a credential of any kind. Secret manager credentials and
    /// other sealed secrets never reach a module, nor do secrets Bruk no longer delivers.
    pub fn is_pickable(&self) -> bool {
        match &self.kind {
            SecretKind::Env { exposure, .. } => exposure.is_delivered(),
            SecretKind::Internal { .. } => self.credential_kind().is_some(),
        }
    }

    /// Validates all model invariants for this record.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("secret id cannot be empty".to_owned());
        }
        match &self.kind {
            SecretKind::Env { .. } => validate_env_name(&self.name)?,
            SecretKind::Internal { purpose } => {
                if self.name.trim().is_empty() {
                    return Err("secret name cannot be empty".to_owned());
                }
                // No circular manager credentials: ManagerAuth MUST be Keychain-backed.
                if matches!(purpose, InternalPurpose::ManagerAuth { .. })
                    && !matches!(self.source, SecretSource::Keychain)
                {
                    return Err(
                        "manager authentication secrets must be stored in the OS Keychain"
                            .to_owned(),
                    );
                }
            }
        }
        if let SecretSource::Manager { manager, reference } = &self.source {
            if manager.trim().is_empty() {
                return Err("secret manager id cannot be empty".to_owned());
            }
            if reference.trim().is_empty() {
                return Err("secret manager reference cannot be empty".to_owned());
            }
            if manager == ONE_PASSWORD_MANAGER_ID {
                validate_op_reference(reference)?;
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Secret manager configuration (persisted in AppPreferences only — never in repository files)
// ---------------------------------------------------------------------------------------------

/// Authentication mode for the built-in 1Password (`op`) manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnePasswordAuthMode {
    /// Recommended for agents & unattended runs: uses `OP_SERVICE_ACCOUNT_TOKEN` from Keychain.
    #[default]
    ServiceAccount,
    /// Interactive Touch ID / desktop app integration.
    DesktopApp,
}

impl OnePasswordAuthMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ServiceAccount => "Service account",
            Self::DesktopApp => "Desktop app",
        }
    }
}

/// Configuration for the built-in 1Password CLI (`op`) secret manager.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnePasswordConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Path to `op` CLI binary (empty uses `op` on `PATH`).
    #[serde(default = "default_op_binary")]
    pub binary_path: String,
    #[serde(default)]
    pub auth_mode: OnePasswordAuthMode,
    /// Account shorthand used only in DesktopApp mode (NEVER passed in ServiceAccount mode).
    #[serde(default)]
    pub desktop_account: String,
    /// Reference to the Keychain-backed `Internal { purpose: ManagerAuth }` service-account token.
    #[serde(default)]
    pub service_account_secret_id: Option<SecretId>,
}

fn default_op_binary() -> String {
    "op".to_owned()
}

impl Default for OnePasswordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            binary_path: default_op_binary(),
            auth_mode: OnePasswordAuthMode::ServiceAccount,
            desktop_account: String::new(),
            service_account_secret_id: None,
        }
    }
}

/// Configuration for a user-defined generic CLI secret manager (`bws`, `vault`, `doppler`, `pass`, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandManagerConfig {
    pub id: ManagerId,
    pub name: String,
    /// Executable path or name on `PATH` (invoked directly via `Command::new`, never via shell).
    pub program: String,
    /// Arguments template containing `{ref}` placeholder.
    pub args: Vec<String>,
    /// Execution timeout in seconds (default 30).
    #[serde(default = "default_command_manager_timeout")]
    pub timeout_secs: u64,
    /// Optional Keychain-backed `Internal { purpose: ManagerAuth }` env vars (e.g. `BWS_ACCESS_TOKEN`).
    #[serde(default)]
    pub auth_env: BTreeMap<String, SecretId>,
    /// Optional substring in stderr that maps non-zero exit to `ReferenceNotFound`.
    #[serde(default)]
    pub not_found_pattern: Option<String>,
    #[serde(default = "default_true_bool")]
    pub enabled: bool,
}

fn default_command_manager_timeout() -> u64 {
    30
}

fn default_true_bool() -> bool {
    true
}

impl CommandManagerConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("manager id cannot be empty".to_owned());
        }
        if self.id == ONE_PASSWORD_MANAGER_ID {
            return Err("manager id '1password' is reserved".to_owned());
        }
        if self.name.trim().is_empty() {
            return Err("manager name cannot be empty".to_owned());
        }
        if self.program.trim().is_empty() {
            return Err("program path cannot be empty".to_owned());
        }
        if !self.args.iter().any(|arg| arg.contains("{ref}")) {
            return Err("arguments must include a '{ref}' placeholder".to_owned());
        }
        if self.timeout_secs == 0 || self.timeout_secs > 300 {
            return Err("timeout must be between 1 and 300 seconds".to_owned());
        }
        for env_name in self.auth_env.keys() {
            validate_env_name(env_name)?;
        }
        Ok(())
    }

    /// True if `{ref}` appears after a standalone `--` argument, allowing refs starting with `-`.
    pub fn ref_is_after_double_dash(&self) -> bool {
        let mut saw_double_dash = false;
        for arg in &self.args {
            if arg == "--" {
                saw_double_dash = true;
            } else if arg.contains("{ref}") {
                return saw_double_dash;
            }
        }
        false
    }
}

/// Application-wide secrets and secret-manager settings stored in `AppPreferences`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SecretsSettings {
    #[serde(default)]
    pub one_password: OnePasswordConfig,
    #[serde(default)]
    pub command_managers: Vec<CommandManagerConfig>,
}

impl SecretsSettings {
    pub fn manager_display_name(&self, manager_id: &str) -> String {
        if manager_id == ONE_PASSWORD_MANAGER_ID {
            return "1Password".to_owned();
        }
        self.command_managers
            .iter()
            .find(|m| m.id == manager_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| manager_id.to_owned())
    }

    /// The secrets these settings refer to: the 1Password service account token and every
    /// command manager's auth variables.
    pub fn referenced_secret_ids(&self) -> BTreeSet<SecretId> {
        self.one_password
            .service_account_secret_id
            .iter()
            .cloned()
            .chain(
                self.command_managers
                    .iter()
                    .flat_map(|manager| manager.auth_env.values().cloned()),
            )
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Validation & preview helpers
// ---------------------------------------------------------------------------------------------

/// Validates an environment variable name against `^[A-Za-z_][A-Za-z0-9_]*$`.
pub fn validate_env_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("secret name cannot be empty".to_owned());
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("secret name cannot be empty".to_owned());
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return Err(format!(
            "secret name '{name}' must start with a letter or '_'"
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "secret name '{name}' can only contain letters, digits, and '_'"
        ));
    }
    Ok(())
}

/// Validates that a Keychain secret value is non-empty and not whitespace-only.
/// Multi-line values with internal newlines are allowed.
pub fn validate_secret_value(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err("secret value cannot be empty or whitespace-only".to_owned());
    }
    Ok(())
}

/// Returns `Some("…<last4>")` ONLY when `value.chars().count() >= 12`; otherwise `None`.
pub fn compute_preview(value: &str) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() < 12 {
        return None;
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    Some(format!("…{tail}"))
}

/// Heuristic indicating whether an env var or HTTP header key likely carries a credential.
/// Excludes known non-secret numeric/config keys like `MAX_*_TOKENS`, `*_TIMEOUT*`, `CACHE_KEY`, `SORT_KEY`.
pub fn looks_like_secret_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return false;
    }
    // Explicit non-secret exclusions from spec §11.
    if upper.contains("TIMEOUT")
        || upper == "CACHE_KEY"
        || upper == "SORT_KEY"
        || upper.ends_with("_CACHE_KEY")
        || upper.ends_with("_SORT_KEY")
        || upper.contains("MAX_TOKENS")
        || (upper.starts_with("MAX_") && upper.ends_with("_TOKENS"))
        || upper.ends_with("_TOKEN_LIMIT")
        || upper.ends_with("_TOKEN_COUNT")
        || upper == "KEY_FORMAT"
        || upper == "PUBLIC_KEY_ID"
    {
        return false;
    }
    if upper == "AUTHORIZATION"
        || upper == "X-API-KEY"
        || upper == "X_API_KEY"
        || upper == "ANTHROPIC_CUSTOM_HEADERS"
    {
        return true;
    }
    const PATTERNS: &[&str] = &[
        "TOKEN",
        "SECRET",
        "API_KEY",
        "APIKEY",
        "ACCESS_KEY",
        "PRIVATE_KEY",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "AUTH",
        "BEARER",
        "PAT",
    ];
    PATTERNS.iter().any(|pat| {
        if *pat == "PAT" {
            upper == "PAT" || upper.ends_with("_PAT") || upper.starts_with("PAT_")
        } else {
            upper.contains(pat)
        }
    })
}

/// Whether a string contains a `${...}` reference.
pub fn contains_env_reference(value: &str) -> bool {
    !factory_types::env_references(value).is_empty()
}

/// Whether `name` looks like an ambient host credential variable that Codex's default
/// shell_environment_policy excludes (`KEY`, `SECRET`, or `TOKEN`, case-insensitive).
pub fn is_ambient_credential_var_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.contains("KEY") || upper.contains("SECRET") || upper.contains("TOKEN")
}

/// Normalizes an arbitrary string into an uppercase env var segment (`[A-Z0-9_]`).
pub fn sanitize_env_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
            prev_underscore = false;
        } else if !out.is_empty() && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    if trimmed.is_empty() {
        "SECRET".to_owned()
    } else if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("S_{trimmed}")
    } else {
        trimmed
    }
}

/// Detects whether pasted secret text has leading/trailing whitespace or trailing newlines.
pub fn has_surrounding_whitespace(value: &str) -> bool {
    !value.is_empty() && value.trim() != value
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn validates_env_names_and_values() {
        assert!(validate_env_name("LINEAR_TOKEN").is_ok());
        assert!(validate_env_name("_PRIVATE_1").is_ok());
        assert!(validate_env_name("").is_err());
        assert!(validate_env_name("1INVALID").is_err());
        assert!(validate_env_name("BAD-NAME").is_err());
        assert!(validate_env_name("BAD NAME").is_err());

        assert!(validate_secret_value("abc").is_ok());
        assert!(validate_secret_value("line1\nline2").is_ok());
        assert!(validate_secret_value("").is_err());
        assert!(validate_secret_value("   \n\t ").is_err());
    }

    #[test]
    fn settings_refer_to_the_service_account_token_and_command_manager_auth_secrets() {
        assert!(
            SecretsSettings::default()
                .referenced_secret_ids()
                .is_empty()
        );

        let mut settings = SecretsSettings::default();
        settings.one_password.service_account_secret_id = Some("op-token".to_owned());
        let manager = |id: &str, auth: &[(&str, &str)]| CommandManagerConfig {
            id: id.to_owned(),
            name: id.to_owned(),
            program: id.to_owned(),
            args: vec!["{ref}".to_owned()],
            timeout_secs: 30,
            auth_env: auth
                .iter()
                .map(|(name, secret)| ((*name).to_owned(), (*secret).to_owned()))
                .collect(),
            not_found_pattern: None,
            enabled: true,
        };
        settings.command_managers = vec![
            manager("bws", &[("BWS_ACCESS_TOKEN", "bws-token")]),
            manager(
                "vault",
                &[("VAULT_TOKEN", "vault-token"), ("VAULT_NS", "vault-ns")],
            ),
            manager("pass", &[]),
        ];
        assert_eq!(
            settings.referenced_secret_ids(),
            ["bws-token", "op-token", "vault-ns", "vault-token"]
                .map(str::to_owned)
                .into_iter()
                .collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn short_secret_preview_returns_none_below_12_chars() {
        assert_eq!(compute_preview("12345678901"), None);
        assert_eq!(compute_preview("123456789012"), Some("…9012".to_owned()));
        assert_eq!(
            compute_preview("ghp_1234567890abcd"),
            Some("…abcd".to_owned())
        );
    }

    /// Previews count characters, not bytes: eleven 4-byte characters are still too short,
    /// and a longer value of multibyte characters keeps its last four whole (BRUK-33).
    #[test]
    fn secret_preview_counts_characters_not_bytes() {
        assert_eq!(compute_preview(&"🔑".repeat(11)), None);
        assert_eq!(
            compute_preview(&"🔑".repeat(12)),
            Some("…🔑🔑🔑🔑".to_owned())
        );
        assert_eq!(
            compute_preview("ключ-доступа-7ф9ж"),
            Some("…7ф9ж".to_owned())
        );
    }

    #[test]
    fn manager_auth_rejects_manager_source_to_prevent_cycles() {
        let record = SecretRecord {
            id: new_secret_id(),
            name: "1Password SA".to_owned(),
            kind: SecretKind::Internal {
                purpose: InternalPurpose::ManagerAuth {
                    manager: ONE_PASSWORD_MANAGER_ID.to_owned(),
                },
            },
            source: SecretSource::Manager {
                manager: ONE_PASSWORD_MANAGER_ID.to_owned(),
                reference: "op://Eng/SA/token".to_owned(),
            },
            state: SecretState::Ready,
            description: String::new(),
            preview: None,
            created_at: 0,
            updated_at: 0,
            last_used_at: None,
            expires_on: None,
        };
        assert!(record.validate().is_err());
    }

    /// A credential's kind names its Keychain item and lets modules' secret pickers offer it;
    /// manager auth tokens stay out of pickers (BRUK-203).
    #[test]
    fn credentials_of_every_kind_are_labelled_by_kind_and_pickable() {
        for (kind, label) in [
            (CredentialKind::GitHubToken, "Bruk: GitHub token — Work"),
            (CredentialKind::ApiKey, "Bruk: API key — Work"),
            (CredentialKind::Other, "Bruk: Other — Work"),
        ] {
            let record = SecretRecord::new_keychain(
                "Work",
                SecretKind::Internal {
                    purpose: InternalPurpose::Credential { credential: kind },
                },
                0,
            );
            assert_eq!(keychain_item_label(&record, None), label);
            assert_eq!(record.credential_kind(), Some(kind));
            assert_eq!(
                record.is_github_token(),
                kind == CredentialKind::GitHubToken
            );
            assert!(record.is_pickable() && record.is_internal());
            assert_eq!(record.env_exposure(), None);
        }
        let manager_token = SecretRecord::new_keychain(
            "Bitwarden",
            SecretKind::Internal {
                purpose: InternalPurpose::ManagerAuth {
                    manager: "bws".to_owned(),
                },
            },
            0,
        );
        assert!(!manager_token.is_pickable());
        assert_eq!(manager_token.credential_kind(), None);
    }

    /// Credentials are saved with their kind, and records with an expiry date keep it as a
    /// date alone; records saved before either still load.
    #[test]
    fn credential_kinds_and_expiry_dates_round_trip_through_json() {
        let kind = SecretKind::Internal {
            purpose: InternalPurpose::Credential {
                credential: CredentialKind::ApiKey,
            },
        };
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(
            json,
            r#"{"kind":"internal","purpose":{"purpose":"credential","credential":"api_key"}}"#
        );
        assert_eq!(serde_json::from_str::<SecretKind>(&json).unwrap(), kind);

        let record = SecretRecord::new_keychain("Work", kind, 0)
            .with_expiry(chrono::NaiveDate::from_ymd_opt(2027, 3, 3));
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["expires_on"], "2027-03-03");
        let back: SecretRecord = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, record);

        let mut undated = json;
        undated.as_object_mut().unwrap().remove("expires_on");
        let back: SecretRecord = serde_json::from_value(undated).unwrap();
        assert_eq!(back.expires_on, None);
        assert!(
            serde_json::to_value(&back)
                .unwrap()
                .get("expires_on")
                .is_none()
        );
    }

    #[test]
    fn secret_key_heuristic_excludes_known_non_secrets() {
        assert!(looks_like_secret_key("LINEAR_TOKEN"));
        assert!(looks_like_secret_key("Authorization"));
        assert!(looks_like_secret_key("OPENAI_API_KEY"));
        assert!(looks_like_secret_key("ANTHROPIC_CUSTOM_HEADERS"));
        assert!(looks_like_secret_key("GITHUB_PAT"));

        assert!(!looks_like_secret_key("MAX_OUTPUT_TOKENS"));
        assert!(!looks_like_secret_key("MAX_TOKENS"));
        assert!(!looks_like_secret_key("REQUEST_TIMEOUT_MS"));
        assert!(!looks_like_secret_key("CACHE_KEY"));
        assert!(!looks_like_secret_key("SORT_KEY"));
        assert!(!looks_like_secret_key("NODE_ENV"));
    }

    #[test]
    fn serde_roundtrips_all_secret_enums_and_variants() {
        let scopes = [
            EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            EnvScope::App {
                shared_with: Sharing::NoProjects,
            },
            EnvScope::App {
                shared_with: Sharing::Projects([1, 2].into_iter().collect()),
            },
            EnvScope::Project(42),
        ];
        for scope in scopes {
            let json = serde_json::to_string(&scope).unwrap();
            let back: EnvScope = serde_json::from_str(&json).unwrap();
            assert_eq!(back, scope);
        }

        let fixes = [
            SecretFix::AddSecret {
                name: "FOO".to_owned(),
                project_id: Some(7),
            },
            SecretFix::EditSecret("sec-1".to_owned()),
            SecretFix::UnlockManager("1password".to_owned()),
            SecretFix::OpenManagerSettings("bws".to_owned()),
            SecretFix::OpenSecretsSettings,
            SecretFix::ResumeQueuedWork { project_id: 3 },
            SecretFix::DeleteLegacyDatabases {
                paths: vec![PathBuf::from("/tmp/factory.db")],
            },
            SecretFix::None,
        ];
        for fix in fixes {
            let json = serde_json::to_string(&fix).unwrap();
            let back: SecretFix = serde_json::from_str(&json).unwrap();
            assert_eq!(back, fix);
        }
    }
}
