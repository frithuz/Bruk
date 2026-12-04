//! An Antigravity session: the shared client's, plus what the module keeps while it runs.

use std::sync::Arc;

use factory_acp::{client::AcpSession, install::AgentLaunch, sign_in::antigravity as sign_in};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentSession, PromptOutcome, PromptRequest, SessionConfigOption, StopReason,
    },
};

use crate::{
    adapter::{SignInPrompts, TurnFailures, TurnReport, USAGE_LIMIT},
    home::CopyTrust,
    login::{BROWSER_SIGN_IN, Login},
};

/// Fails a turn the server ended with an MCP server's failure in its reply, so the host offers to
/// start again without that server, and one it ended with its own error as the reply's last message
/// (BRUK-151); notes a login a turn found gone (the server's auth error, its error saying the
/// turn's model calls lost the login, or a Google sign-in it started by itself), so the status says
/// signed out and the error says how to sign in again, and one a turn proved, so the status says
/// signed in; keeps the installed version while the server runs; and removes the trust entry of the
/// throwaway copy it works in, if it does, once it closes (BRUK-150).
pub(crate) struct AntigravitySession {
    // Dropped in this order: the session (which stops the server), the copy's trust entry, then
    // the lease on the version it ran.
    inner: Arc<AcpSession>,
    copy_trust: Option<CopyTrust>,
    failures: TurnFailures,
    prompts: SignInPrompts,
    login: Login,
    _launch: AgentLaunch,
}

impl AntigravitySession {
    pub(crate) fn new(
        inner: Arc<AcpSession>,
        copy_trust: Option<CopyTrust>,
        failures: TurnFailures,
        prompts: SignInPrompts,
        login: Login,
        launch: AgentLaunch,
    ) -> Self {
        Self {
            inner,
            copy_trust,
            failures,
            prompts,
            login,
            _launch: launch,
        }
    }

    /// The error for a turn the server ended with its own error as the last message: a sign-in when
    /// it says the login is gone, a usage limit when it says so, and otherwise just its words.
    fn turn_error(&self, error: String) -> AgentError {
        if sign_in::reply_reports_lost_login(&error) {
            self.login.lost(&error)
        } else if error.starts_with(USAGE_LIMIT) {
            AgentError::QuotaExceeded {
                message: error,
                resets_at: None,
            }
        } else {
            AgentError::other(error)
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
        self.failures.start_turn(self.inner.session_id());
        let outcome = self.inner.prompt(request, cancel);
        let report = self.failures.end_turn();
        // The server wanted to sign in again in the browser, and was stopped.
        if self.prompts.seen() {
            return Err(self.login.lost(BROWSER_SIGN_IN));
        }
        match (outcome, report) {
            (Err(err @ AgentError::McpServerFailed { .. }), _) => Err(err),
            // The session started, so it had a login, and that login is gone now.
            (Err(AgentError::AuthRequired { message }), _) => Err(self.login.lost(&message)),
            (
                _,
                TurnReport {
                    mcp_failure: Some(failure),
                    ..
                },
            ) => Err(failure.into_error()),
            // The turn ended as if it had worked, but with the server's error as its last message:
            // it failed, which proves nothing about the login.
            (
                Ok(outcome),
                TurnReport {
                    error: Some(error), ..
                },
            ) if outcome.stop_reason != StopReason::Cancelled => Err(self.turn_error(error)),
            // The model answered, so the login works.
            (Ok(outcome), _) if outcome.stop_reason != StopReason::Cancelled => {
                self.login.proved();
                Ok(outcome)
            }
            (outcome, _) => outcome,
        }
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.inner.steer(note)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.inner.cancel()
    }

    fn close(&self) -> Result<(), AgentError> {
        let closed = self.inner.close();
        if let Some(copy_trust) = &self.copy_trust {
            copy_trust.forget();
        }
        closed
    }
}
