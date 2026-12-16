//! A Codex session: the shared client's, failing the turns codex-acp ends as if they had worked.

use std::sync::Arc;

use factory_acp::client::AcpSession;
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentSession, PromptOutcome, PromptRequest, SessionConfigOption, StopReason,
    },
};

use crate::adapter::TurnFailures;

/// Fails a turn codex-acp ended as if it had worked, with Codex's error as the reply's last message
/// (BRUK-151), with that error: the session's event filter has left it out of the reply. A sign-in
/// error or a usage limit, which codex-acp reports as the turn's error, stays as the client reads
/// it.
pub(crate) struct CodexSession {
    inner: Arc<AcpSession>,
    failures: TurnFailures,
    home: Option<std::path::PathBuf>,
}

impl CodexSession {
    pub(crate) fn new(
        inner: Arc<AcpSession>,
        failures: TurnFailures,
        home: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            inner,
            failures,
            home,
        }
    }

    fn check_account(&self) -> Result<(), AgentError> {
        if let Some(path) = &self.home {
            factory_acp::sign_in::codex::check_identity(
                path,
                self.inner.connection().pushed_auth_status().as_ref(),
            )?;
        }
        Ok(())
    }
}

impl AgentSession for CodexSession {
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
        self.check_account()?;
        self.failures.start_turn();
        let outcome = self.inner.prompt(request, cancel);
        let error = self.failures.end_turn();
        match (outcome, error) {
            // The turn ended as if it had worked, but with Codex's error as its last message.
            (Ok(outcome), Some(error)) if outcome.stop_reason != StopReason::Cancelled => {
                Err(AgentError::other(error))
            }
            (outcome, _) => outcome,
        }
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.check_account()?;
        self.inner.steer(note)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.inner.cancel()
    }

    fn close(&self) -> Result<(), AgentError> {
        self.inner.close()
    }
}
