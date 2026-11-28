//! A session's environment: project variables and secrets the host resolved.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

use crate::{ModuleError, secret::SecretEnv};

/// Names the environment the host resolved for one session (a workflow step or a chat turn).
///
/// Modules pass it on, normally to [`ProcessEnvMode::Session`](super::ProcessEnvMode::Session),
/// so the host injects the variables into the agent's process and the module never holds the
/// secret values. The token itself carries no data.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionEnvToken(String);

impl SessionEnvToken {
    /// Hosts mint tokens; modules get them in a
    /// [`SessionStartRequest`](crate::agent::SessionStartRequest).
    pub fn new(handle: impl Into<String>) -> Self {
        Self(handle.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionEnvToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SessionEnvToken").field(&self.0).finish()
    }
}

/// Reads a session's resolved environment.
pub trait EnvironmentService: Send + Sync {
    /// The project's variables that aren't secrets.
    fn project_plain_vars(
        &self,
        token: &SessionEnvToken,
    ) -> Result<BTreeMap<String, String>, ModuleError>;

    /// The whole environment an agent gets: project variables and "Agent and steps" secrets.
    /// Requires [`Capability::AgentEnvironment`](crate::Capability::AgentEnvironment). Prefer
    /// [`ProcessEnvMode::Session`](super::ProcessEnvMode::Session) when the values only need to
    /// reach a child process.
    fn agent_env(&self, token: &SessionEnvToken) -> Result<SecretEnv, ModuleError>;
}
