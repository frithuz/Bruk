//! The module host that runs the agents, for the runner and chats.

use std::{fmt, sync::Arc, time::Duration};

use factory_module_api::agent::SandboxMode;
use factory_types::{ProjectSandboxMode, ProviderKind};

use crate::{
    ModuleHost,
    slot::{HOST_START_LIMIT, HostState, HostWaitError, ModuleHostSlot},
};

/// The agents the user has added in Settings \u{203a} Providers, and where the module host that
/// runs their workflow steps and chat turns is kept, for the runner and chats. The host is taken
/// when a session is about to open ([`AgentModules::wait_for_host`]), so work queued while it
/// starts waits for it.
#[derive(Clone)]
pub struct AgentModules {
    host: ModuleHostSlot,
    agents: Vec<ProviderKind>,
    start_limit: Duration,
}

impl Default for AgentModules {
    fn default() -> Self {
        Self {
            host: ModuleHostSlot::new(),
            agents: Vec::new(),
            start_limit: HOST_START_LIMIT,
        }
    }
}

/// Why [`AgentModules::wait_for_host`] gave no host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoHost {
    /// The work was stopped while it waited for the host to start.
    Stopped,
    /// Why the agent can't run, naming it.
    Unavailable(String),
}

impl AgentModules {
    /// No agents and no host.
    pub fn none() -> Self {
        Self::default()
    }

    /// `agents` are the ones the user added; the host in `host` runs their sessions. An agent
    /// that isn't added doesn't run, even when its module is loaded.
    pub fn new(host: ModuleHostSlot, agents: impl IntoIterator<Item = ProviderKind>) -> Self {
        let mut list = Vec::new();
        for agent in agents {
            if !list.contains(&agent) {
                list.push(agent);
            }
        }
        Self {
            host,
            agents: list,
            start_limit: HOST_START_LIMIT,
        }
    }

    /// Waits at most `limit` for the host to start, instead of [`HOST_START_LIMIT`].
    pub fn with_start_limit(mut self, limit: Duration) -> Self {
        self.start_limit = limit;
        self
    }

    /// Why `provider`'s steps and chat turns can't run, without waiting: it isn't added, the host
    /// isn't running or didn't start, or no loaded module provides the agent. `None` when they
    /// can run now, or once the host has started. The reason names the agent.
    pub fn unavailable(&self, provider: ProviderKind) -> Option<String> {
        match self.check(provider) {
            Check::Unavailable(reason) => Some(reason),
            Check::Ready(_) | Check::Starting => None,
        }
    }

    /// The host that runs `provider`'s sessions when it is up now and provides the agent,
    /// without waiting.
    pub fn ready_host(&self, provider: ProviderKind) -> Option<Arc<ModuleHost>> {
        match self.check(provider) {
            Check::Ready(host) => Some(host),
            Check::Starting | Check::Unavailable(_) => None,
        }
    }

    /// Whether `provider`'s steps and chat turns can run, now or once the host has started.
    pub fn can_run(&self, provider: ProviderKind) -> bool {
        self.unavailable(provider).is_none()
    }

    /// The host that runs `provider`'s sessions, or why there is none. While the host starts,
    /// `on_wait` is called once and this waits for it, until it is up, the start limit passes,
    /// or `stopped` says the work was stopped.
    pub fn wait_for_host(
        &self,
        provider: ProviderKind,
        on_wait: impl FnOnce(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<ModuleHost>, NoHost> {
        match self.check(provider) {
            Check::Ready(host) => return Ok(host),
            Check::Unavailable(reason) => return Err(NoHost::Unavailable(reason)),
            Check::Starting => {}
        }
        on_wait();
        log::info!(
            target: "bruk::modules",
            "host.waiting provider={} limit_ms={}",
            provider.slug(),
            self.start_limit.as_millis()
        );
        match self.host.wait(self.start_limit, stopped) {
            Ok(host) => self
                .provided_by(provider, host)
                .map_err(NoHost::Unavailable),
            Err(HostWaitError::Stopped) => Err(NoHost::Stopped),
            Err(err) => {
                log::warn!(
                    target: "bruk::modules",
                    "host.wait_failed provider={} error={err:?}",
                    provider.slug()
                );
                Err(NoHost::Unavailable(cant_start(provider, &err)))
            }
        }
    }

    fn check(&self, provider: ProviderKind) -> Check {
        if !self.agents.contains(&provider) {
            return Check::Unavailable(format!(
                "{} isn't added. Add it in Settings \u{203a} Providers to use it.",
                provider.label()
            ));
        }
        match self.host.state() {
            HostState::Starting => Check::Starting,
            HostState::Ready(host) => match self.provided_by(provider, host) {
                Ok(host) => Check::Ready(host),
                Err(reason) => Check::Unavailable(reason),
            },
            HostState::NotRunning => {
                Check::Unavailable(cant_start(provider, &HostWaitError::NotRunning))
            }
            HostState::Failed(reason) => {
                Check::Unavailable(cant_start(provider, &HostWaitError::Failed(reason)))
            }
        }
    }

    /// `host`, when one of its modules provides `provider`.
    fn provided_by(
        &self,
        provider: ProviderKind,
        host: Arc<ModuleHost>,
    ) -> Result<Arc<ModuleHost>, String> {
        if host.provides(provider.slug()) {
            return Ok(host);
        }
        let why = host
            .failures()
            .iter()
            .map(|failure| failure.error.to_string())
            .next()
            .map(|error| format!(" (a module didn't load: {error})"))
            .unwrap_or_default();
        Err(format!(
            "No agent module for {} is loaded{why}.",
            provider.label()
        ))
    }
}

enum Check {
    Ready(Arc<ModuleHost>),
    Starting,
    Unavailable(String),
}

/// Why `provider` can't start when the host isn't there.
fn cant_start(provider: ProviderKind, err: &HostWaitError) -> String {
    format!("{} can't start: {err}", provider.label())
}

impl fmt::Debug for AgentModules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentModules")
            .field("host", &self.host)
            .field("agents", &self.agents)
            .field("start_limit", &self.start_limit)
            .finish()
    }
}

/// Bruk's sandbox mode as the module API names it.
pub fn sandbox_mode(mode: ProjectSandboxMode) -> SandboxMode {
    match mode {
        ProjectSandboxMode::ReadOnly => SandboxMode::ReadOnly,
        ProjectSandboxMode::WorkspaceWrite => SandboxMode::WorkspaceWrite,
        ProjectSandboxMode::FullAccess => SandboxMode::FullAccess,
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, thread, time::Instant};

    use super::*;

    fn never() -> bool {
        false
    }

    fn no_host(answer: Result<Arc<ModuleHost>, NoHost>) -> NoHost {
        match answer {
            Ok(_) => panic!("expected no host"),
            Err(err) => err,
        }
    }

    #[test]
    fn an_agent_needs_adding_and_a_host_with_its_module() {
        let modules = AgentModules::new(
            ModuleHostSlot::new(),
            [ProviderKind::Claude, ProviderKind::Claude],
        );
        assert_eq!(modules.agents, [ProviderKind::Claude]);
        assert!(!modules.can_run(ProviderKind::Claude));
        let reason = modules.unavailable(ProviderKind::Claude).unwrap();
        assert_eq!(
            reason,
            "Claude can't start: Bruk's agents aren't running. Quit and reopen Bruk to start them."
        );
        assert_eq!(
            no_host(modules.wait_for_host(
                ProviderKind::Claude,
                || panic!("nothing to wait for"),
                &never
            )),
            NoHost::Unavailable(reason)
        );
        assert_eq!(
            modules.unavailable(ProviderKind::Codex).unwrap(),
            "Codex isn't added. Add it in Settings \u{203a} Providers to use it."
        );

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            crate::ModuleHostConfig::new(dir.path().join("modules")),
            Vec::new(),
        ));
        let modules = AgentModules::new(ModuleHostSlot::running(host), [ProviderKind::Codex]);
        assert_eq!(
            modules.unavailable(ProviderKind::Codex).unwrap(),
            "No agent module for Codex is loaded."
        );
        assert!(AgentModules::none().agents.is_empty());
    }

    #[test]
    fn an_added_agent_waits_for_a_starting_host_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        let modules = AgentModules::new(slot.clone(), [ProviderKind::Claude]);
        // Work queued now can run once the host is up.
        assert!(modules.can_run(ProviderKind::Claude));
        assert!(!modules.can_run(ProviderKind::Codex));

        let up = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            slot.started(
                start,
                Arc::new(ModuleHost::start(
                    crate::ModuleHostConfig::new(dir.path().join("modules")),
                    Vec::new(),
                )),
            );
        });
        let waited = Cell::new(false);
        let got = modules.wait_for_host(ProviderKind::Claude, || waited.set(true), &never);
        up.join().unwrap();
        assert!(waited.get());
        // The host that came up has no module for Claude.
        assert_eq!(
            no_host(got),
            NoHost::Unavailable("No agent module for Claude is loaded.".to_owned())
        );
    }

    #[test]
    fn a_wait_past_the_start_limit_fails_naming_the_agent() {
        let slot = ModuleHostSlot::new();
        let _start = slot.begin_start();
        let modules = AgentModules::new(slot, [ProviderKind::Claude])
            .with_start_limit(Duration::from_millis(100));
        let began = Instant::now();
        let NoHost::Unavailable(reason) =
            no_host(modules.wait_for_host(ProviderKind::Claude, || {}, &never))
        else {
            panic!("the host never starts, and nothing stopped the wait");
        };
        assert!(began.elapsed() >= Duration::from_millis(100));
        assert_eq!(
            reason,
            "Claude can't start: Bruk's agents were still starting after 1 second. Quit and reopen Bruk to try again."
        );
        assert!(!reason.contains("CLI"), "{reason}");
    }
}
