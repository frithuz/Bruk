//! The module host that runs the agents, for the runner and chats.

use std::{fmt, sync::Arc, time::Duration};

use factory_module_api::agent::SandboxMode;
use factory_types::{AgentProviderId, ProjectSandboxMode, ProviderLabel};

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
    agents: Vec<AgentProviderId>,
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
    /// The host is up, but doesn't run the agent's sessions: its module is turned off, or no
    /// module Bruk loaded provides it. Only an agent's host ([`AgentModules::wait_for_host`])
    /// says so; as a reason, it is what [`NotProvided`] says.
    NotProvided(NotProvided),
}

/// Why the host that is up doesn't run an agent's sessions ([`AgentModules::not_provided`]),
/// for whoever says it in their own words: a run held for it says it as Bruk's settings would.
/// As text, it says why and what to do: `"Claude runs through the Claude module, which is turned
/// off. Turn it on in Settings › Modules."`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotProvided {
    /// `provider` runs through the module named `module`, which is turned off.
    TurnedOff {
        provider: AgentProviderId,
        module: String,
    },
    /// No module Bruk loaded provides `provider`. `failure` is why the first module that didn't
    /// load didn't, when one didn't.
    NotLoaded {
        provider: AgentProviderId,
        failure: Option<String>,
    },
}

impl fmt::Display for NotProvided {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TurnedOff { provider, module } => write!(
                f,
                "{} runs through the {module} module, which is turned off. Turn it on in Settings \u{203a} Modules.",
                provider.label()
            ),
            Self::NotLoaded { provider, failure } => {
                write!(f, "No agent module for {} is loaded", provider.label())?;
                if let Some(error) = failure {
                    write!(f, " (a module didn't load: {error})")?;
                }
                f.write_str(".")
            }
        }
    }
}

impl AgentModules {
    /// Capture the open profile without waiting for agent discovery. Never
    /// use a previous folder's host during a swap.
    pub fn telemetry(&self) -> Option<crate::telemetry::Telemetry> {
        match self.host.state() {
            HostState::Ready(host) => Some(host.telemetry.clone()),
            _ => None,
        }
    }

    /// Snapshot only the loaded versions. No discovery, provider calls or
    /// access to credentials when a workflow freezes its configuration.
    pub fn module_versions(&self) -> Vec<(String, String)> {
        match self.host.state() {
            HostState::Ready(host) => host
                .modules()
                .into_iter()
                .map(|module| (module.id.to_string(), module.version))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// No agents and no host.
    pub fn none() -> Self {
        Self::default()
    }

    /// `agents` are the ones the user added; the host in `host` runs their sessions. An agent
    /// that isn't added doesn't run, even when its module is loaded.
    pub fn new(host: ModuleHostSlot, agents: impl IntoIterator<Item = AgentProviderId>) -> Self {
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
    pub fn unavailable(&self, provider: &AgentProviderId) -> Option<String> {
        match self.check(provider) {
            Check::Unavailable(reason) => Some(reason),
            Check::NotProvided(why) => Some(why.to_string()),
            Check::Ready(_) | Check::Starting => None,
        }
    }

    /// Why the host that is up doesn't run `provider`'s sessions, without waiting: the module that
    /// provides the agent is turned off, or no loaded module provides it. `None` while the host
    /// starts or isn't running, and when it provides the agent; whether the agent is added is
    /// left to whoever asks. A run stops before a step whose agent this rules out instead of
    /// failing at it (BRUK-105).
    pub fn not_provided(&self, provider: &AgentProviderId) -> Option<NotProvided> {
        if !self.agents.contains(provider) {
            return None;
        }
        match self.host.state() {
            HostState::Ready(host) => self.provided_by(provider, host).err(),
            HostState::Starting | HostState::NotRunning | HostState::Failed(_) => None,
        }
    }

    /// The host that runs `provider`'s sessions when it is up now and provides the agent,
    /// without waiting.
    pub fn ready_host(&self, provider: &AgentProviderId) -> Option<Arc<ModuleHost>> {
        match self.check(provider) {
            Check::Ready(host) => Some(host),
            Check::Starting | Check::Unavailable(_) | Check::NotProvided(_) => None,
        }
    }

    /// Whether `provider`'s steps and chat turns can run, now or once the host has started.
    pub fn can_run(&self, provider: &AgentProviderId) -> bool {
        self.unavailable(provider).is_none()
    }

    /// The host that runs `provider`'s sessions, or why there is none. While the host starts,
    /// `on_wait` is called once and this waits for it, until it is up, the start limit passes,
    /// or `stopped` says the work was stopped. A host that is up, or comes up, without the agent
    /// says why ([`NoHost::NotProvided`]), so a run can stop before the step rather than fail it.
    pub fn wait_for_host(
        &self,
        provider: &AgentProviderId,
        on_wait: impl FnOnce(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<ModuleHost>, NoHost> {
        match self.check(provider) {
            Check::Ready(host) => return Ok(host),
            Check::Unavailable(reason) => return Err(NoHost::Unavailable(reason)),
            Check::NotProvided(why) => return Err(NoHost::NotProvided(why)),
            Check::Starting => {}
        }
        on_wait();
        log::info!(
            target: "bruk::modules",
            "host.waiting provider={} limit_ms={}",
            provider.as_str(),
            self.start_limit.as_millis()
        );
        match self.host.wait(self.start_limit, stopped) {
            Ok(host) => self
                .provided_by(provider, host)
                .map_err(NoHost::NotProvided),
            Err(HostWaitError::Stopped) => Err(NoHost::Stopped),
            Err(err) => {
                log::warn!(
                    target: "bruk::modules",
                    "host.wait_failed provider={} code={}",
                    provider.as_str(),
                    match &err {
                        HostWaitError::NotRunning => "not_running",
                        HostWaitError::TimedOut(_) => "timeout",
                        HostWaitError::Failed(_) => "startup_failed",
                        HostWaitError::Stopped => "stopped",
                    }
                );
                Err(NoHost::Unavailable(cant_start(provider, &err)))
            }
        }
    }

    /// The host whose modules provide the issue source `source` (`issues.backend`), or why there
    /// is none, for workflow steps that comment on or label their issue. Waits while the host
    /// starts, as [`AgentModules::wait_for_host`] does. An issue source needs no agent added.
    pub fn wait_for_issue_source(
        &self,
        source: &str,
        on_wait: impl FnOnce(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<ModuleHost>, NoHost> {
        let host = match self.host.state() {
            HostState::Ready(host) => host,
            HostState::Starting => {
                on_wait();
                match self.host.wait(self.start_limit, stopped) {
                    Ok(host) => host,
                    Err(HostWaitError::Stopped) => return Err(NoHost::Stopped),
                    Err(err) => return Err(NoHost::Unavailable(cant_reach(source, &err))),
                }
            }
            HostState::NotRunning => {
                return Err(NoHost::Unavailable(cant_reach(
                    source,
                    &HostWaitError::NotRunning,
                )));
            }
            HostState::Failed(reason) => {
                return Err(NoHost::Unavailable(cant_reach(
                    source,
                    &HostWaitError::Failed(reason),
                )));
            }
        };
        if host.issue_source(source).is_some() {
            return Ok(host);
        }
        if let Some(module) = host.module_for_issue_source(source) {
            return Err(NoHost::Unavailable(format!(
                "This project's issues come from the {} module, which is turned off. Turn it on in Settings \u{203a} Modules.",
                module.manifest.name
            )));
        }
        Err(NoHost::Unavailable(format!(
            "No module provides the issue source `{source}` this project uses. Pick another under Project Settings \u{203a} Issues & intake."
        )))
    }

    /// Whether the step type `uses` names changes the run's files, as its module's descriptor says
    /// (BRUK-175): `None` while the host isn't up, or when no module that is on provides it.
    pub fn step_type_writes(&self, uses: &str) -> Option<bool> {
        match self.host.state() {
            HostState::Ready(host) => host.step_type(uses).map(|info| info.descriptor.writes),
            _ => None,
        }
    }

    /// The host whose modules provide the step type `uses` names (`step.type`), or why there is
    /// none, for a workflow's module steps. Waits while the host starts, as
    /// [`AgentModules::wait_for_host`] does. A step type needs no agent added.
    pub fn wait_for_step_type(
        &self,
        uses: &str,
        on_wait: impl FnOnce(),
        stopped: &dyn Fn() -> bool,
    ) -> Result<Arc<ModuleHost>, NoHost> {
        let host = match self.host.state() {
            HostState::Ready(host) => host,
            HostState::Starting => {
                on_wait();
                match self.host.wait(self.start_limit, stopped) {
                    Ok(host) => host,
                    Err(HostWaitError::Stopped) => return Err(NoHost::Stopped),
                    Err(err) => return Err(NoHost::Unavailable(cant_run_step(uses, &err))),
                }
            }
            HostState::NotRunning => {
                return Err(NoHost::Unavailable(cant_run_step(
                    uses,
                    &HostWaitError::NotRunning,
                )));
            }
            HostState::Failed(reason) => {
                return Err(NoHost::Unavailable(cant_run_step(
                    uses,
                    &HostWaitError::Failed(reason),
                )));
            }
        };
        if host.step_type(uses).is_some() {
            return Ok(host);
        }
        if let Some(module) = host.module_for_step_type(uses) {
            return Err(NoHost::Unavailable(format!(
                "This step runs through the {} module, which is turned off. Turn it on in Settings › Modules.",
                module.manifest.name
            )));
        }
        Err(NoHost::Unavailable(format!(
            "No module provides the step type `{}`. Install or turn on the module it comes from, or remove the step.",
            uses.trim()
        )))
    }

    fn check(&self, provider: &AgentProviderId) -> Check {
        if !self.agents.contains(provider) {
            return Check::Unavailable(format!(
                "{} isn't added. Add it in Settings \u{203a} Providers to use it.",
                provider.label()
            ));
        }
        match self.host.state() {
            HostState::Starting => Check::Starting,
            HostState::Ready(host) => match self.provided_by(provider, host) {
                Ok(host) => Check::Ready(host),
                Err(why) => Check::NotProvided(why),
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
        provider: &AgentProviderId,
        host: Arc<ModuleHost>,
    ) -> Result<Arc<ModuleHost>, NotProvided> {
        if host.provides(provider.as_str()) {
            return Ok(host);
        }
        if let Some(module) = host
            .module_for_agent(provider.as_str())
            .filter(|module| !module.enabled)
        {
            return Err(NotProvided::TurnedOff {
                provider: provider.clone(),
                module: module.manifest.name,
            });
        }
        Err(NotProvided::NotLoaded {
            provider: provider.clone(),
            failure: host
                .failures()
                .iter()
                .map(|failure| failure.error.to_string())
                .next(),
        })
    }
}

enum Check {
    Ready(Arc<ModuleHost>),
    Starting,
    Unavailable(String),
    NotProvided(NotProvided),
}

/// Why issue source `source` can't be reached when the host isn't there.
fn cant_reach(source: &str, err: &HostWaitError) -> String {
    format!("The issue source `{source}` can't be reached: {err}")
}

/// Why a step of type `uses` can't run when the host isn't there.
fn cant_run_step(uses: &str, err: &HostWaitError) -> String {
    format!("The step type `{}` can't run: {err}", uses.trim())
}

/// Why `provider` can't start when the host isn't there.
fn cant_start(provider: &AgentProviderId, err: &HostWaitError) -> String {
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
    use std::{cell::Cell, sync::mpsc, thread};

    use super::*;

    fn agent(id: &'static str) -> AgentProviderId {
        AgentProviderId::from_static(id)
    }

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
        let modules = AgentModules::new(ModuleHostSlot::new(), [agent("claude"), agent("claude")]);
        assert_eq!(modules.agents, [agent("claude")]);
        assert!(!modules.can_run(&agent("claude")));
        let reason = modules.unavailable(&agent("claude")).unwrap();
        assert_eq!(
            reason,
            "Claude can't start: Bruk's agents aren't running. Quit and reopen Bruk to start them."
        );
        assert_eq!(
            no_host(modules.wait_for_host(
                &agent("claude"),
                || panic!("nothing to wait for"),
                &never
            )),
            NoHost::Unavailable(reason)
        );
        assert_eq!(
            modules.unavailable(&agent("codex")).unwrap(),
            "Codex isn't added. Add it in Settings \u{203a} Providers to use it."
        );

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            crate::ModuleHostConfig::new(dir.path().join("modules")),
            Vec::new(),
        ));
        let modules = AgentModules::new(ModuleHostSlot::running(host), [agent("codex")]);
        assert_eq!(
            modules.unavailable(&agent("codex")).unwrap(),
            "No agent module for Codex is loaded."
        );
        let not_loaded = NotProvided::NotLoaded {
            provider: agent("codex"),
            failure: None,
        };
        assert_eq!(
            modules.not_provided(&agent("codex")),
            Some(not_loaded.clone())
        );
        assert_eq!(
            no_host(modules.wait_for_host(&agent("codex"), || panic!("it's up"), &never)),
            NoHost::NotProvided(not_loaded)
        );
        // An agent that isn't added is left to whoever asks.
        assert_eq!(modules.not_provided(&agent("claude")), None);
        assert!(AgentModules::none().agents.is_empty());
    }

    #[test]
    fn an_agent_whose_module_is_turned_off_says_so() {
        struct Off;

        impl factory_module_api::Module for Off {
            fn manifest(&self) -> factory_module_api::ModuleManifest {
                factory_module_api::ModuleManifest::new(
                    factory_module_api::ModuleId::from_static("bruk.claude"),
                    "Claude",
                    "1.0.0",
                )
                .with_agent_provider(agent("claude"))
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(crate::MemorySettings::new());
        crate::SettingsBackend::set_module_enabled(
            settings.as_ref(),
            &factory_module_api::ModuleId::from_static("bruk.claude"),
            false,
        )
        .unwrap();
        let host = Arc::new(ModuleHost::start(
            crate::ModuleHostConfig::new(dir.path().join("modules")).with_settings(settings),
            vec![Arc::new(Off)],
        ));
        let modules = AgentModules::new(ModuleHostSlot::running(host), [agent("claude")]);
        assert_eq!(
            modules.unavailable(&agent("claude")).unwrap(),
            "Claude runs through the Claude module, which is turned off. Turn it on in Settings \u{203a} Modules."
        );
        // Who asks gets the module's name rather than a message to take apart.
        let off = NotProvided::TurnedOff {
            provider: agent("claude"),
            module: "Claude".to_owned(),
        };
        assert_eq!(modules.not_provided(&agent("claude")), Some(off.clone()));
        assert_eq!(
            no_host(modules.wait_for_host(&agent("claude"), || panic!("it's up"), &never)),
            NoHost::NotProvided(off)
        );
    }

    #[test]
    fn an_added_agent_waits_for_a_starting_host_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        let modules = AgentModules::new(slot.clone(), [agent("claude")]);
        // Work queued now can run once the host is up.
        assert!(modules.can_run(&agent("claude")));
        assert!(!modules.can_run(&agent("codex")));

        // The host comes up once the work waits for it.
        let (waiting_tx, waiting) = mpsc::channel();
        let up = thread::spawn(move || {
            waiting.recv_timeout(Duration::from_secs(10)).unwrap();
            slot.started(
                start,
                Arc::new(ModuleHost::start(
                    crate::ModuleHostConfig::new(dir.path().join("modules")),
                    Vec::new(),
                )),
            );
        });
        let waited = Cell::new(false);
        let got = modules.wait_for_host(
            &agent("claude"),
            || {
                waited.set(true);
                waiting_tx.send(()).unwrap();
            },
            &never,
        );
        up.join().unwrap();
        assert!(waited.get());
        // The host that came up has no module for Claude.
        let NoHost::NotProvided(why) = no_host(got) else {
            panic!("the host is up");
        };
        assert_eq!(why.to_string(), "No agent module for Claude is loaded.");
    }

    #[test]
    fn a_wait_past_the_start_limit_fails_naming_the_agent() {
        let slot = ModuleHostSlot::new();
        let _start = slot.begin_start();
        // A limit that has passed at once, which still reads as a second.
        let modules = AgentModules::new(slot, [agent("claude")]).with_start_limit(Duration::ZERO);
        let NoHost::Unavailable(reason) =
            no_host(modules.wait_for_host(&agent("claude"), || {}, &never))
        else {
            panic!("the host never starts, and nothing stopped the wait");
        };
        assert_eq!(
            reason,
            "Claude can't start: Bruk's agents were still starting after 1 second. Quit and reopen Bruk to try again."
        );
        assert!(!reason.contains("CLI"), "{reason}");
    }
}
