//! A Claude session: the shared client's, plus what the module keeps while it runs.

use std::sync::Arc;

use factory_acp::{client::AcpSession, install::AgentLaunch};
use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{AgentError, AgentSession, PromptOutcome, PromptRequest, SessionConfigOption},
};

use crate::{costs::CostLedger, home::Scratch};

/// Keeps the installed version and the session's temporary folder while the adapter runs, and
/// notes the session's running cost after every turn, and again once it's closed (with what
/// Claude reported after its last answer), so a reopened session counts its first turn, and only
/// that.
pub(crate) struct ClaudeSession {
    // Dropped in this order: the session (which stops the adapter), then its temporary folder,
    // then the lease on the version it ran.
    inner: Arc<AcpSession>,
    _scratch: Scratch,
    _launch: AgentLaunch,
    ctx: ModuleContext,
    costs: Arc<CostLedger>,
}

impl ClaudeSession {
    pub(crate) fn new(
        inner: Arc<AcpSession>,
        scratch: Scratch,
        launch: AgentLaunch,
        ctx: ModuleContext,
        costs: Arc<CostLedger>,
    ) -> Self {
        Self {
            inner,
            _scratch: scratch,
            _launch: launch,
            ctx,
            costs,
        }
    }

    fn record_cost(&self) {
        if let Some(total) = self.inner.cost_total_micros() {
            self.costs.record(&self.ctx, self.inner.session_id(), total);
        }
    }
}

impl AgentSession for ClaudeSession {
    fn session_id(&self) -> &str {
        self.inner.session_id()
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        self.inner.config_options()
    }

    fn check_prompt(&self) -> Result<(), AgentError> {
        crate::login::check_identity(
            &self.ctx,
            crate::login::method(&self.ctx).as_deref(),
            self.inner.connection().pushed_auth_status().as_ref(),
        )
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        self.check_prompt()?;
        let outcome = self.inner.prompt(request, cancel);
        self.record_cost();
        outcome
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.check_prompt()?;
        self.inner.steer(note)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        self.inner.cancel()
    }

    fn close(&self) -> Result<(), AgentError> {
        // Once closed, nothing changes the total any more.
        let closed = self.inner.close();
        self.record_cost();
        closed
    }
}
