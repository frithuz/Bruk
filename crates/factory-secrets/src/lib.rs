//! Profile-local bindings and authorized access to secrets through module providers.
mod keychain;
mod providers;
pub use factory_module_api::CancelToken as CancellationToken;
pub use factory_module_api::secret_provider::MutationKind;
pub use keychain::{KEYCHAIN_MODULE, KEYCHAIN_STORE, KeychainModule};
pub use providers::*;

pub mod expiry;
pub mod handled;

pub mod redactor;
pub mod resolver;
pub mod store;

use factory_types::ProjectId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use chrono::NaiveDate;
pub use expiry::{
    EXPIRES_SOON_DAYS, ExpiryState, expiry_date_input, format_expiry_date, local_today,
    parse_expiry_date,
};
pub use handled::HandledSecrets;
pub use redactor::{Redactable, SecretRedactor, StreamingRedactor};
pub use resolver::{
    ChatSecretsCache, ResolvedSecrets, ResolvedValue, RunSecretsCache, SecretResolver,
    SecretsCache, SecretsMetadataSnapshot, ValueOrigin, provider_context,
};
#[cfg(target_os = "macos")]
pub use store::MacOsKeychainStore;
pub use store::{
    BRUK_KEYCHAIN_SERVICE, DEV_KEYCHAIN_SERVICE, MemoryStore, SecretError, SecretStore,
    StoreStatus, default_secret_store, profile_secret_store,
};

pub use factory_types::{
    CredentialKind, EnvScope, Exposure, InternalPurpose, SecretFailure, SecretFix, SecretId,
    SecretKind, SecretProblem, SecretState, Sharing,
};

/// Generates a new random UUID v4 [`SecretId`].
pub fn new_secret_id() -> SecretId {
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
    pub binding: SecretBinding,
    pub revision: u64,
    pub pending: Option<PendingSecret>,
    pub state: SecretState,
    #[serde(default)]
    pub description: String,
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
        let id = new_secret_id();
        Self {
            binding: SecretBinding::keychain(&id),
            id,
            name: name.into(),
            kind,
            revision: 0,
            pending: None,
            state: SecretState::Ready,
            description: String::new(),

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

    /// Labels are metadata. Never read an item or display its locator to render a row.
    pub fn display_label(&self) -> String {
        let b = &self.binding;
        if b.is_keychain() {
            return b.store_label.clone();
        }
        format!("{} · {}", b.store_label, b.item_label)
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
    /// "Agent and steps" Env secret, or a credential of any kind. Other sealed secrets never reach a module, nor do secrets Bruk no longer delivers.
    pub fn is_pickable(&self) -> bool {
        match &self.kind {
            SecretKind::Env { exposure, .. } => exposure.is_delivered(),
            SecretKind::Internal { .. } => self.credential_kind().is_some(),
        }
    }

    /// Validates all model invariants for this record.
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id)
            || self.name.trim().is_empty()
            || self.name.len() > 256
            || self.name.contains(char::is_control)
        {
            return Err("Invalid secret name or ID.".into());
        }
        if let SecretKind::Env { scope, .. } = &self.kind {
            validate_env_name(&self.name)?;
            if matches!(scope, EnvScope::Project(0))
                || matches!(scope,EnvScope::App{shared_with:Sharing::Projects(ids)} if ids.contains(&0))
            {
                return Err("Invalid project scope.".into());
            }
        }
        self.binding.validate(&self.id)?;
        if let Some(p) = &self.pending
            && (!valid_id(&p.operation_id)
                || !valid_id(&p.item_key)
                || p.revision != self.revision
                || !valid_id(&p.profile))
        {
            return Err("Invalid pending secret operation.".into());
        }
        Ok(())
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

/// The default only seeds a new editor. A saved record always carries its own destination.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SecretsSettings {
    #[serde(default)]
    pub preferred_store: Option<(String, String)>,
}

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

/// Structured payloads need a narrower rule than environment-variable
/// suggestions. Fields such as input_tokens, author and secret_id are metadata.
pub fn is_secret_field(key: &str) -> bool {
    let name = key.trim().replace('-', "_").to_ascii_lowercase();
    [
        "authorization",
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "access_key",
        "private_key",
        "credential",
        "bearer",
        "pat",
        "secret_value",
        "private_input",
        "clientsecret",
        "accesstoken",
        "refreshtoken",
        "idtoken",
    ]
    .iter()
    .any(|suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('_'))
    })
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
            SecretFix::OpenProviderSettings("bws".to_owned()),
            SecretFix::OpenSecretsSettings,
            SecretFix::ResumeQueuedWork { project_id: 3 },
            SecretFix::None,
        ];
        for fix in fixes {
            let json = serde_json::to_string(&fix).unwrap();
            let back: SecretFix = serde_json::from_str(&json).unwrap();
            assert_eq!(back, fix);
        }
    }
}
