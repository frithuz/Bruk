//! Session environments: the project variables and secrets the host resolved for one session, and
//! the opaque tokens modules pass around instead of the values.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex},
};

use factory_module_api::{
    CancelToken, ModuleError, ModuleId,
    secret::SecretEnv,
    services::{EnvironmentService, SessionEnvToken},
};
use factory_secrets::{SecretRedactor, resolver::ResolvedSecrets, resolver::ValueOrigin};

use crate::lock;

/// The environment one session (a workflow step or a chat turn) runs with: the project's plain
/// variables, its "Agent and steps" secrets, the SSH agent socket, the `PATH` its processes get,
/// and the names that must never reach the agent.
///
/// The host keeps it and gives the module a [`SessionEnvToken`] instead. The host injects the
/// values into processes the module starts with
/// [`ProcessEnvMode::Session`](factory_module_api::services::ProcessEnvMode::Session), and fills
/// in the session's MCP servers' `${VAR}`s from it. `Debug` shows names only.
#[derive(Clone, Default)]
pub struct SessionEnvironment {
    plain_vars: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
    ssh_auth_sock: Option<String>,
    path: Option<String>,
    stripped: BTreeSet<String>,
}

impl SessionEnvironment {
    pub fn new() -> Self {
        Self::default()
    }

    /// The environment of a resolved execution: its plain project variables, its "Agent and
    /// steps" secrets, and everything it says to keep out of child processes (excluded app
    /// secrets, `Internal` names, Bruk's tool tokens).
    pub fn from_resolved(resolved: &ResolvedSecrets) -> Self {
        use secrecy::ExposeSecret;

        let mut env = Self::new();
        for (name, value) in &resolved.values {
            let raw = value.value.expose_secret().to_owned();
            match value.origin {
                ValueOrigin::Secret { .. } => {
                    env.secrets.insert(name.clone(), raw);
                }
                ValueOrigin::PlainProjectVar => {
                    env.plain_vars.insert(name.clone(), raw);
                }
            }
        }
        env.stripped
            .extend(resolved.strip_from_child_env.iter().cloned());
        env
    }

    /// Adds a plain (non-secret) project variable.
    #[must_use]
    pub fn with_plain_var(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.plain_vars.insert(name.into(), value.into());
        self
    }

    /// Adds an "Agent and steps" secret.
    #[must_use]
    pub fn with_secret(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.secrets.insert(name.into(), value.into());
        self
    }

    /// The `SSH_AUTH_SOCK` the session's processes get, instead of the one Bruk inherited.
    #[must_use]
    pub fn with_ssh_auth_sock(mut self, path: impl Into<String>) -> Self {
        self.ssh_auth_sock = Some(path.into());
        self
    }

    /// The `PATH` the session's processes get in place of Bruk's own: the login shell's, for a
    /// project that inherits it (BRUK-225). A `PATH` among the project's variables, or one the
    /// module sets, still wins.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// A variable that must never reach the session's processes.
    #[must_use]
    pub fn with_stripped(mut self, name: impl Into<String>) -> Self {
        self.stripped.insert(name.into());
        self
    }

    pub fn plain_vars(&self) -> &BTreeMap<String, String> {
        &self.plain_vars
    }

    pub fn secret_names(&self) -> impl Iterator<Item = &str> {
        self.secrets.keys().map(String::as_str)
    }

    pub fn ssh_auth_sock(&self) -> Option<&str> {
        self.ssh_auth_sock.as_deref()
    }

    /// The `PATH` the session's processes get in place of Bruk's own, if it has one of its own.
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Names kept out of the session's processes, on top of Bruk's own tool tokens.
    pub fn stripped(&self) -> &BTreeSet<String> {
        &self.stripped
    }

    /// Plain variables and secrets together (a secret wins over a plain variable of the same
    /// name), without the stripped names: what the agent gets, and what MCP servers' `${VAR}`s
    /// are filled in from.
    pub fn agent_env(&self) -> BTreeMap<String, String> {
        self.plain_vars
            .iter()
            .chain(&self.secrets)
            .filter(|(name, _)| {
                !self.stripped.contains(*name) && !crate::process::is_internal(name)
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// A redactor for the session's secret values.
    pub fn redactor(&self) -> SecretRedactor {
        SecretRedactor::from_raw_pairs(
            self.secrets
                .iter()
                .map(|(name, value)| (name.clone(), value.clone())),
        )
    }
}

impl fmt::Debug for SessionEnvironment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionEnvironment")
            .field("plain_vars", &self.plain_vars.keys().collect::<Vec<_>>())
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .field("ssh_auth_sock", &self.ssh_auth_sock.is_some())
            .field("path", &self.path.is_some())
            .field("stripped", &self.stripped)
            .finish()
    }
}

struct Registered {
    retired: CancelToken,
    module_id: ModuleId,
    env: Arc<SessionEnvironment>,
}

/// Every session environment currently handed out, by token. A token only resolves for the
/// module it was issued to.
#[derive(Default)]
pub(crate) struct SessionEnvRegistry {
    entries: Mutex<BTreeMap<String, Registered>>,
}

impl SessionEnvRegistry {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Issues a token for `env`, valid for `module_id` until the lease is dropped.
    pub(crate) fn register(
        self: &Arc<Self>,
        module_id: &ModuleId,
        env: SessionEnvironment,
    ) -> SessionEnvLease {
        let token = format!("session-{}", uuid::Uuid::new_v4().simple());
        lock(&self.entries).insert(
            token.clone(),
            Registered {
                retired: CancelToken::new(),
                module_id: module_id.clone(),
                env: Arc::new(env),
            },
        );
        SessionEnvLease {
            registry: Arc::clone(self),
            token: SessionEnvToken::new(token),
        }
    }

    /// The environment behind `token`, if it was issued to `module_id` and is still live.
    pub(crate) fn resolve(
        &self,
        module_id: &ModuleId,
        token: &SessionEnvToken,
    ) -> Option<Arc<SessionEnvironment>> {
        lock(&self.entries)
            .get(token.as_str())
            .filter(|entry| entry.module_id == *module_id)
            .map(|entry| Arc::clone(&entry.env))
    }

    /// A process may be starting while the step returns or a session closes.
    /// A hook attached after retirement must still run immediately.
    pub(crate) fn retired(&self, module: &ModuleId, token: &SessionEnvToken) -> CancelToken {
        if let Some(entry) = lock(&self.entries).get(token.as_str())
            && &entry.module_id == module
        {
            return entry.retired.clone();
        }
        let retired = CancelToken::new();
        retired.cancel();
        retired
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        lock(&self.entries).len()
    }
}

/// Keeps a session's token valid. Dropping it retires the token.
pub(crate) struct SessionEnvLease {
    registry: Arc<SessionEnvRegistry>,
    token: SessionEnvToken,
}

impl SessionEnvLease {
    pub(crate) fn token(&self) -> &SessionEnvToken {
        &self.token
    }
}

impl Drop for SessionEnvLease {
    fn drop(&mut self) {
        let removed = lock(&self.registry.entries).remove(self.token.as_str());
        if let Some(entry) = removed {
            entry.retired.cancel();
        }
    }
}

/// [`EnvironmentService`] for one module.
pub(crate) struct HostEnvironmentService {
    module_id: ModuleId,
    registry: Arc<SessionEnvRegistry>,
}

impl HostEnvironmentService {
    pub(crate) fn new(module_id: ModuleId, registry: Arc<SessionEnvRegistry>) -> Self {
        Self {
            module_id,
            registry,
        }
    }

    fn resolve(&self, token: &SessionEnvToken) -> Result<Arc<SessionEnvironment>, ModuleError> {
        self.registry
            .resolve(&self.module_id, token)
            .ok_or_else(|| ModuleError::not_found("the session environment"))
    }
}

impl EnvironmentService for HostEnvironmentService {
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        let env = self.resolve(token)?;
        Ok(env
            .plain_vars
            .iter()
            .filter(|(name, _)| !env.stripped.contains(*name) && !crate::process::is_internal(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect())
    }

    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        Ok(self.resolve(token)?.agent_env().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(id: &'static str) -> ModuleId {
        ModuleId::from_static(id)
    }

    #[test]
    fn tokens_resolve_only_for_their_module_and_only_while_leased() {
        let registry = SessionEnvRegistry::new();
        let env = SessionEnvironment::new().with_plain_var("REGION", "eu");
        let lease = registry.register(&module("bruk.codex"), env);
        let token = lease.token().clone();

        assert!(registry.resolve(&module("bruk.codex"), &token).is_some());
        assert!(registry.resolve(&module("bruk.claude"), &token).is_none());

        drop(lease);
        assert!(registry.resolve(&module("bruk.codex"), &token).is_none());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn the_service_hides_stripped_names_and_secrets_from_plain_vars() {
        let registry = SessionEnvRegistry::new();
        let env = SessionEnvironment::new()
            .with_plain_var("REGION", "eu")
            .with_plain_var("GH_TOKEN", "ghp_should_not_leak")
            .with_secret("LINEAR_API_KEY", "lin_api_0123456789")
            .with_stripped("GH_TOKEN");
        let lease = registry.register(&module("bruk.codex"), env);
        let service = HostEnvironmentService::new(module("bruk.codex"), registry.clone());

        let plain = service.project_plain_vars(lease.token()).unwrap();
        assert_eq!(plain.keys().collect::<Vec<_>>(), ["REGION"]);

        let agent = service.agent_env(lease.token()).unwrap();
        assert_eq!(agent.get("LINEAR_API_KEY"), Some("lin_api_0123456789"));
        assert!(!agent.contains("GH_TOKEN"));

        let other = HostEnvironmentService::new(module("bruk.claude"), registry);
        assert!(matches!(
            other.agent_env(lease.token()),
            Err(ModuleError::NotFound { .. })
        ));
    }

    #[test]
    fn debug_never_shows_values() {
        let env = SessionEnvironment::new().with_secret("API_KEY", "sk-live-0123456789");
        let shown = format!("{env:?}");
        assert!(shown.contains("API_KEY"), "{shown}");
        assert!(!shown.contains("sk-live"), "{shown}");
    }
}
