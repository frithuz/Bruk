//! An Antigravity session: the shared client's, plus what the module keeps while it runs.

use std::sync::Arc;

use factory_acp::{client::AcpSession, install::AgentLaunch};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentSession, PromptOutcome, PromptRequest, SessionConfigOption, StopReason,
    },
};

use crate::{adapter::McpFailures, login::Login};

/// Fails a turn the server ended with an MCP server's failure in its reply, so the host offers to
/// start again without that server; notes a login a turn found gone, so the status says signed
/// out and the error says how to sign in again, and one a turn proved, so the status says signed
/// in; and keeps the installed version while the server runs.
pub(crate) struct AntigravitySession {
    // Dropped in this order: the session (which stops the server), then the lease on the version
    // it ran.
    inner: Arc<AcpSession>,
    failures: McpFailures,
    login: Login,
    _launch: AgentLaunch,
}

impl AntigravitySession {
    pub(crate) fn new(
        inner: Arc<AcpSession>,
        failures: McpFailures,
        login: Login,
        launch: AgentLaunch,
    ) -> Self {
        Self {
            inner,
            failures,
            login,
            _launch: launch,
        }
    }
}

impl AgentSession for AntigravitySession {
    fn session_id(&self) -> &str {
        self.inner.session_id()
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        self.inner.config_options()
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        self.failures.start_turn();
        let outcome = self.inner.prompt(request, cancel);
        match (outcome, self.failures.end_turn()) {
            (Err(err @ AgentError::McpServerFailed { .. }), _) => Err(err),
            // The session started, so it had a login, and that login is gone now.
            (Err(AgentError::AuthRequired { message }), _) => Err(self.login.lost(&message)),
            (_, Some(failure)) => Err(failure.into_error()),
            // The model answered, so the login works.
            (Ok(outcome), None) if outcome.stop_reason != StopReason::Cancelled => {
                self.login.proved();
                Ok(outcome)
            }
            (outcome, None) => outcome,
        }
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.inner.steer(note)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.inner.cancel()
    }

    fn close(&self) -> Result<(), AgentError> {
        self.inner.close()
    }
}
