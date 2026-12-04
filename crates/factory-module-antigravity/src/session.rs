//! An Antigravity session: the shared client's, plus what the module keeps while it runs.

use std::sync::Arc;

use factory_acp::{client::AcpSession, install::AgentLaunch};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentSession, PromptOutcome, PromptRequest, SessionConfigOption, StopReason,
    },
};

use crate::{
    adapter::{SignInPrompts, TurnFailures, TurnReport},
    home::CopyTrust,
    login::{BROWSER_SIGN_IN, Login},
};

/// Fails a turn the server ended with an MCP server's failure in its reply, so the host offers to
/// start again without that server; notes a login a turn found gone (the server's auth error, a
/// reply saying its model calls lost the login, or a Google sign-in it started by itself), so the
/// status says signed out and the error says how to sign in again, and one a turn proved, so the
/// status says signed in; keeps the installed version while the server runs; and removes the trust
/// entry of the throwaway copy it works in, if it does, once it closes (BRUK-150).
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
            // The turn ended as if it had worked, but its model calls found the login gone, which
            // proves nothing.
            (
                Ok(_),
                TurnReport {
                    lost_login: Some(message),
                    ..
                },
            ) => Err(self.login.lost(&message)),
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
