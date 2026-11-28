//! Session environments scripted by the test.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use super::lock;
use crate::{
    ModuleError,
    secret::SecretEnv,
    services::{EnvironmentService, SessionEnvToken},
};

#[derive(Debug, Clone, Default)]
struct SessionVars {
    plain: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
}

fn to_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// An [`EnvironmentService`] whose sessions the test sets up. Unknown tokens fail with
/// [`ModuleError::NotFound`].
#[derive(Debug, Default)]
pub struct FakeEnvironmentService {
    sessions: Mutex<HashMap<SessionEnvToken, SessionVars>>,
    next: AtomicU64,
}

impl FakeEnvironmentService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a session with project variables `plain_vars` and "Agent and steps" `secrets`, and
    /// returns its token.
    pub fn add_session(
        &self,
        plain_vars: &[(&str, &str)],
        secrets: &[(&str, &str)],
    ) -> SessionEnvToken {
        let token = SessionEnvToken::new(format!(
            "test-session-{}",
            self.next.fetch_add(1, Ordering::SeqCst)
        ));
        self.insert_session(token.clone(), plain_vars, secrets);
        token
    }

    /// Sets the variables of the session `token` names.
    pub fn insert_session(
        &self,
        token: SessionEnvToken,
        plain_vars: &[(&str, &str)],
        secrets: &[(&str, &str)],
    ) {
        lock(&self.sessions).insert(
            token,
            SessionVars {
                plain: to_map(plain_vars),
                secrets: to_map(secrets),
            },
        );
    }

    fn session(&self, token: &SessionEnvToken) -> Result<SessionVars, ModuleError> {
        lock(&self.sessions).get(token).cloned().ok_or_else(|| {
            ModuleError::not_found(format!("the session environment `{}`", token.as_str()))
        })
    }
}

impl EnvironmentService for FakeEnvironmentService {
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError> {
        Ok(self.session(token)?.plain)
    }

    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError> {
        let SessionVars { mut plain, secrets } = self.session(token)?;
        plain.extend(secrets);
        Ok(SecretEnv::from(plain))
    }
}
