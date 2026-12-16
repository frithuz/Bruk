//! Bruk's own agent modules end to end, for headless tests of the host, the runner, chats and the
//! app: each module's real agent, adapter and all, loaded into a real
//! [`ModuleHost`](crate::ModuleHost), with the fake ACP agent ([`FakeAcpAgent`]) standing in for
//! the agent it installs and starts.
//!
//! [`ModuleUnderTest`] wraps Claude's, Codex's or Antigravity's module. Its `init` puts an install
//! of the tested adapter version in the module's version store, as the settings page would, then
//! runs the test's own install hook ([`ModuleUnderTest::with_init`]). Its agent is the module's
//! own, with every call made in a context whose process service is the fake agent: everything the
//! module starts, its adapter included, is a fake agent speaking ACP. The rest of the host's
//! services (storage, settings, secrets) are the host's, so the module keeps its files and
//! settings where it would in the app. The agent says it's installed and signed in, without
//! asking the fake, and offers the models and effort levels the fake does, so checks and the host's
//! status refreshes add nothing to what the fake receives.
//!
//! [`BuiltinAgent::fake`] sets the fake up to answer as each agent's adapter does when a session
//! opens: its capabilities, sign-in methods, modes, models and effort levels, and for Codex a
//! `messageId` on the reply's message chunks. Turns are the test's (`FakeAcpAgent::on_prompt`).
//!
//! Built with the `testing` feature, or in this crate's own tests.
//!
//! ```ignore
//! let fake = BuiltinAgent::Codex.fake().on_prompt(|turn| {
//!     turn.message("Done.");
//!     FakeTurnEnd::end_turn()
//! });
//! let module = ModuleUnderTest::new(BuiltinAgent::Codex, fake);
//! let host = ModuleHost::start(ModuleHostConfig::new(modules_dir), vec![module.module()]);
//! ```

mod otlp;
pub use otlp::OtlpReceiver;

use std::{
    fmt, fs,
    sync::{Arc, Mutex},
};

use factory_acp::{
    install::{InstalledVersion, VersionStore},
    toolchain::Tool,
};
use factory_module_api::{
    AgentProviderId, CancelToken, Module, ModuleContext, ModuleError, ModuleManifest,
    agent::{
        AgentDescriptor, AgentError, AgentProvider, AgentSession, AgentSessionCallbacks,
        AgentStatus, AuthEventSink, AuthStatus, InstallStatus, SessionStartRequest, SignInRequest,
    },
    settings::SelectChoice,
};
use serde_json::{Value, json};

use crate::lock;

/// The fake agent and what its turns work with, for tests that don't depend on `factory-acp`
/// themselves.
pub use factory_acp::testing::{FakeAcpAgent, FakeMcpServer, FakeTurn, FakeTurnEnd};

/// The OS a [`ModuleUnderTest`] tells its module it runs on unless told otherwise
/// ([`ModuleUnderTest::on_os`]): macOS, where Bruk runs and Claude's command sandbox works, so
/// tests answer the same on every machine.
pub const DEFAULT_OS: &str = "macos";

/// One of the agents of Bruk's built-in modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinAgent {
    Claude,
    Codex,
    Antigravity,
}

impl BuiltinAgent {
    /// Every one, in the order Bruk loads their modules.
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    /// The agent's provider id (`"claude"`).
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => factory_module_claude::PROVIDER_ID,
            Self::Codex => factory_module_codex::PROVIDER_ID,
            Self::Antigravity => factory_module_antigravity::PROVIDER_ID,
        }
    }

    pub fn provider_id(self) -> AgentProviderId {
        AgentProviderId::from_static(self.id())
    }

    /// The agent's name, as its descriptor and Bruk's messages give it (`"Claude"`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The adapter version the module installs in tests: the one BRUK-74 records as tested.
    pub fn tested_version(self) -> &'static str {
        match self {
            Self::Claude => "0.113.0",
            Self::Codex => "2.12.1",
            Self::Antigravity => "1.5.27",
        }
    }

    /// The modes the agent's sessions offer, and the one a new session starts in. Codex starts in
    /// `agent`, as `codex-acp` does when nothing sets its starting mode: the fake doesn't read
    /// `INITIAL_AGENT_MODE`, so only the mode the client sets keeps a session out of it.
    pub fn modes(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Claude => ("default", &["default", "acceptEdits", "plan"]),
            Self::Codex => (
                "agent",
                &["agent", "read-only", "workspace-write", "agent-full-access"],
            ),
            Self::Antigravity => ("default", &["default", "accept-edits", "plan"]),
        }
    }

    /// The id of the session option that holds the agent's model, and the models it offers, the
    /// first being a new session's.
    pub fn models(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Claude => ("model", &["default", "opus", "sonnet", "haiku"]),
            Self::Codex => ("model", &["gpt-5.5", "gpt-5.5-mini"]),
            Self::Antigravity => ("model", &["gemini-3.8-flash", "gemini-4-neon"]),
        }
    }

    /// The id of the session option that holds the agent's reasoning effort, and the levels it
    /// offers, the first being a new session's.
    pub fn efforts(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Claude => ("effort", &["default", "low", "medium", "high", "max"]),
            Self::Codex => ("reasoning_effort", &["medium", "low", "high", "xhigh"]),
            Self::Antigravity => ("thought_level", &["high", "low", "medium", "extra_high"]),
        }
    }

    /// A fake agent that answers as this agent's adapter does when a session opens: its
    /// capabilities and sign-in methods, and the session options of [`BuiltinAgent::modes`],
    /// [`BuiltinAgent::models`] and [`BuiltinAgent::efforts`]. It is signed in from the start.
    /// Codex's gives the reply's message chunks a `messageId`, as codex-acp does for the model's
    /// own text: a chunk without one ending the turn is Codex's error
    /// (`FakeTurn::message_without_id`).
    pub fn fake(self) -> FakeAcpAgent {
        let select = |id: &str, category: &str, (current, values): (&str, &[&str])| {
            json!({
                "id": id, "name": id, "type": "select", "category": category,
                "currentValue": current,
                "options": values
                    .iter()
                    .map(|value| json!({ "value": value, "name": value }))
                    .collect::<Vec<_>>(),
            })
        };
        let (model_id, models) = self.models();
        let (effort_id, efforts) = self.efforts();
        let mode = select("mode", "mode", self.modes());
        let model = select(model_id, "model", (models[0], models));
        let effort = select(effort_id, "thought_level", (efforts[0], efforts));
        let fake = match self {
            Self::Claude => FakeAcpAgent::new()
                .with_capabilities(json!({ "auth": { "logout": {}, "status": {} } }))
                .with_config_options(json!([
                    mode,
                    model,
                    effort,
                    { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": false },
                ]))
                .pushing_status_on_initialize(),
            Self::Codex => FakeAcpAgent::new()
                .with_account_kind("account")
                .with_auth_methods(json!([
                    { "id": "api-key", "name": "API key" },
                    { "id": "chat-gpt-device-code", "name": "Device code" },
                    { "id": "chat-gpt", "name": "Browser" },
                ]))
                .with_config_options(json!([mode, model, effort]))
                .pushing_status_on_initialize()
                .with_message_ids(),
            // agy acp 1.5.27.
            Self::Antigravity => FakeAcpAgent::new()
                .with_capabilities(json!({
                    "loadSession": true,
                    "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
                    "mcpCapabilities": { "http": true, "sse": false },
                    "sessionCapabilities": { "close": {}, "resume": {}, "list": {}, "additionalDirectories": {} },
                    "auth": { "logout": {} },
                    "_meta": { "antigravity": { "tier": true, "systemPrompt": { "append": true } } },
                }))
                .with_auth_methods(json!([
                    { "id": "oauth-personal", "name": "Sign in with Google" },
                    { "id": "gemini-api-key", "name": "Gemini API key" },
                ]))
                .with_config_options(json!([model, effort, mode])),
        };
        fake.set_signed_in(true);
        fake
    }

    /// The choices of `values`, for a status.
    fn choices(values: &[&str]) -> Vec<SelectChoice> {
        values
            .iter()
            .map(|value| SelectChoice::new(*value, *value))
            .collect()
    }
}

impl fmt::Display for BuiltinAgent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The module's own agent.
enum RealAgent {
    Claude(factory_module_claude::ClaudeAgent),
    Codex(factory_module_codex::CodexAgent),
    Antigravity(factory_module_antigravity::AntigravityAgent),
}

impl RealAgent {
    fn new(agent: BuiltinAgent) -> Self {
        match agent {
            BuiltinAgent::Claude => Self::Claude(factory_module_claude::ClaudeAgent::new()),
            // Never the user's own login.
            BuiltinAgent::Codex => {
                Self::Codex(factory_module_codex::CodexAgent::new().with_user_auth_files([]))
            }
            BuiltinAgent::Antigravity => {
                Self::Antigravity(factory_module_antigravity::AntigravityAgent::new())
            }
        }
    }

    fn provider(&self) -> &dyn AgentProvider {
        match self {
            Self::Claude(agent) => agent,
            Self::Codex(agent) => agent,
            Self::Antigravity(agent) => agent,
        }
    }

    fn manifest(&self) -> ModuleManifest {
        match self {
            Self::Claude(_) => factory_module_claude::ClaudeModule::new().manifest(),
            Self::Codex(_) => factory_module_codex::CodexModule::new().manifest(),
            Self::Antigravity(_) => factory_module_antigravity::AntigravityModule::new().manifest(),
        }
    }

    /// Puts `version` of the agent's adapter in its version store, as installing it from the
    /// registry would, and for Codex Bruk's Node.js too. The files are empty: the fake agent
    /// stands in for whatever runs them.
    fn install(&self, ctx: &ModuleContext, version: &str) -> Result<(), ModuleError> {
        let install = |store: &VersionStore, version: &str, files: &[&str]| {
            let staged = store.stage(ctx, version)?;
            for file in files {
                let path = staged.path().join(file);
                let written = path
                    .parent()
                    .map_or(Ok(()), fs::create_dir_all)
                    .and_then(|()| fs::write(&path, ""));
                written.map_err(|err| {
                    ModuleError::other(format!("couldn't write {}: {err}", path.display()))
                })?;
            }
            store
                .commit(ctx, staged, InstalledVersion::new(version, files[0]))
                .map(drop)
        };
        match self {
            Self::Claude(agent) => install(
                agent.installer().store(),
                version,
                &["claude-agent-acp", "claude"],
            ),
            Self::Codex(agent) => {
                install(
                    agent.installer().store(),
                    version,
                    &["node_modules/@agentclientprotocol/codex-acp/dist/index.js"],
                )?;
                install(
                    agent.installer().toolchain().store(Tool::Node),
                    "26.13.1",
                    &["bin/node"],
                )
            }
            Self::Antigravity(agent) => {
                install(agent.installer().store(), version, &["antigravity"])
            }
        }
    }
}

type InitHook = dyn Fn(&ModuleContext) -> Result<(), ModuleError> + Send + Sync;

/// The agent of a [`ModuleUnderTest`]: the module's own, called with the fake agent as its process
/// service.
struct AgentUnderTest {
    agent: BuiltinAgent,
    real: RealAgent,
    fake: FakeAcpAgent,
    os: String,
    init: Option<Arc<InitHook>>,
    /// Every session asked for, as the host passed it on.
    starts: Mutex<Vec<SessionStartRequest>>,
    accounts: Mutex<Vec<String>>,
}

impl AgentUnderTest {
    /// `ctx` with the fake agent as its process service and log, on [`AgentUnderTest::os`].
    fn ctx(&self, ctx: &ModuleContext) -> ModuleContext {
        let scoped = ModuleContext::new(
            ctx.module_id().clone(),
            // Only the fake process service sees this. The fake Codex has no external
            // login candidates, and the other adapters use the test's own fixtures.
            ctx.host()
                .clone()
                .with_os(self.os.clone())
                .with_provider_logins(factory_module_api::ProviderLogins::Shared),
            self.fake.services(ctx.services().clone()),
        );
        match ctx.account() {
            Some(account) => scoped.with_account(account.clone(), ctx.automatic()),
            None => scoped,
        }
    }
}

impl AgentProvider for AgentUnderTest {
    fn descriptor(&self) -> AgentDescriptor {
        self.real.provider().descriptor()
    }

    /// Installed at the tested version and signed in, offering the fake's models and levels.
    fn status(&self, _ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let mut auth = AuthStatus::signed_in();
        if let AuthStatus::SignedIn { method_id, .. } = &mut auth {
            *method_id = self
                .descriptor()
                .account_methods
                .iter()
                .find(|m| m.ownership == factory_module_api::agent::LoginOwnership::Managed)
                .map(|m| m.id.clone());
        }
        Ok(
            AgentStatus::new(InstallStatus::installed(self.agent.tested_version()), auth)
                .with_models(BuiltinAgent::choices(self.agent.models().1))
                .with_efforts(BuiltinAgent::choices(self.agent.efforts().1)),
        )
    }

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        self.real
            .provider()
            .sign_in(&self.ctx(ctx), request, events, cancel)
    }

    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        self.real.provider().sign_out(&self.ctx(ctx))
    }

    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.real.provider().forget_secrets(&self.ctx(ctx))
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        lock(&self.accounts).push(ctx.account().map_or(self.agent.id(), |a| a.id()).to_owned());
        lock(&self.starts).push(request.clone());
        self.real
            .provider()
            .open_session(&self.ctx(ctx), request, callbacks, cancel)
    }
}

/// Claude's, Codex's or Antigravity's module, its agent with the fake ACP agent in place of the
/// agent it installs and starts. Clones share the module: load [`ModuleUnderTest::module`] into a
/// host, and keep a clone to look at what the fake received.
#[derive(Clone)]
pub struct ModuleUnderTest {
    inner: Arc<AgentUnderTest>,
}

impl ModuleUnderTest {
    /// `agent`'s module, starting `fake` (usually [`BuiltinAgent::fake`], with the test's turns)
    /// wherever it would start its agent.
    pub fn new(agent: BuiltinAgent, fake: FakeAcpAgent) -> Self {
        Self {
            inner: Arc::new(AgentUnderTest {
                agent,
                real: RealAgent::new(agent),
                fake,
                os: DEFAULT_OS.to_owned(),
                init: None,
                starts: Mutex::default(),
                accounts: Mutex::default(),
            }),
        }
    }

    /// Tells the module it runs on `os` (as in `std::env::consts::OS`), [`DEFAULT_OS`] otherwise.
    #[must_use]
    pub fn on_os(self, os: impl Into<String>) -> Self {
        self.with_inner(|inner| inner.os = os.into())
    }

    /// Runs `init` as the module loads, after the adapter is installed: to save settings, put
    /// files in the module's folders, or install another version.
    #[must_use]
    pub fn with_init(
        self,
        init: impl Fn(&ModuleContext) -> Result<(), ModuleError> + Send + Sync + 'static,
    ) -> Self {
        self.with_inner(|inner| inner.init = Some(Arc::new(init)))
    }

    fn with_inner(self, change: impl FnOnce(&mut AgentUnderTest)) -> Self {
        let mut inner = Arc::try_unwrap(self.inner)
            .unwrap_or_else(|_| panic!("set a ModuleUnderTest up before cloning it"));
        change(&mut inner);
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn agent(&self) -> BuiltinAgent {
        self.inner.agent
    }

    /// The fake agent the module starts.
    pub fn fake(&self) -> &FakeAcpAgent {
        &self.inner.fake
    }

    /// Every session the host asked the agent for, in order, as the host filled it in.
    pub fn starts(&self) -> Vec<SessionStartRequest> {
        lock(&self.inner.starts).clone()
    }

    /// Account IDs at the adapter boundary, including subagents.
    pub fn account_ids(&self) -> Vec<String> {
        lock(&self.inner.accounts).clone()
    }

    pub fn clear_starts(&self) {
        lock(&self.inner.accounts).clear();
        lock(&self.inner.starts).clear();
    }

    /// The module, to load into a host.
    pub fn module(&self) -> Arc<dyn Module> {
        Arc::new(self.clone())
    }

    /// The ids of the sessions the agent was asked to prompt, in the order of their first turn.
    pub fn prompted_sessions(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for params in self.inner.fake.received("session/prompt") {
            if let Some(id) = params.get("sessionId").and_then(Value::as_str)
                && !ids.iter().any(|seen| seen == id)
            {
                ids.push(id.to_owned());
            }
        }
        ids
    }
}

impl Module for ModuleUnderTest {
    fn manifest(&self) -> ModuleManifest {
        self.inner.real.manifest()
    }

    /// Installs the tested adapter version, then runs the test's install hook. Fetches nothing:
    /// the module's own `init`, which starts reading the registry, doesn't run.
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        self.inner
            .real
            .install(ctx, self.inner.agent.tested_version())?;
        match &self.inner.init {
            Some(init) => init(ctx),
            None => Ok(()),
        }
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::clone(&self.inner) as Arc<dyn AgentProvider>]
    }
}

#[cfg(test)]
#[test]
fn independent_claude_keys_use_separate_homes_and_reopen_the_original_session() {
    use crate::{ModuleHost, ModuleHostConfig, SessionRequest};
    use factory_acp::sign_in::claude::API_KEY_LOGIN;
    use factory_module_api::agent::SandboxMode;
    let dir = tempfile::tempdir().unwrap();
    let fake = BuiltinAgent::Claude.fake().with_status_for_env(|env| {
        env.contains_key("ANTHROPIC_API_KEY").then(||json!({
            "state":"authenticated", "accounts":[{"label":"API key", "active":true, "_meta":{"kind":"api_key"}}]
        }))
    });
    let module = ModuleUnderTest::new(BuiltinAgent::Claude, fake);
    let host = ModuleHost::start(
        ModuleHostConfig::new(dir.path().join("modules")),
        vec![module.module()],
    );
    let work = "claude:11111111111111111111111111111111";
    let cancel = CancelToken::new();
    let sign_in = |id, key: &str| {
        host.sign_in(
            id,
            SignInRequest::new(API_KEY_LOGIN).with_secret_input(key),
            &|_| {},
            &cancel,
        )
        .unwrap()
    };
    sign_in("claude", "fake-personal-key");
    sign_in(work, "fake-work-key");
    let request = |id: &str| {
        SessionRequest::new(
            BuiltinAgent::Claude.provider_id(),
            dir.path(),
            SandboxMode::FullAccess,
        )
        .with_account_id(id)
    };
    let open = |request| {
        host.open_session(request, Arc::new(|_| {}), &cancel)
            .unwrap()
    };
    let (personal, business) = std::thread::scope(|scope| {
        let first = scope.spawn(|| open(request("claude")));
        let second = open(request(work));
        (first.join().unwrap(), second)
    });
    let session = business.session_id().to_owned();
    sign_in("claude", "fake-rotated-key");
    let prompt = || factory_module_api::agent::PromptRequest::text("hello");
    assert!(personal.prompt(prompt(), &cancel).is_err());
    business.prompt(prompt(), &cancel).unwrap();
    assert_eq!(module.fake().received("session/prompt").len(), 1);
    personal.close();
    business.close();
    host.forget_secrets("claude").unwrap();
    open(request(work).with_resume_session_id(session)).close();
    let specs = module.fake().spawned();
    let homes = |key: &str| {
        specs
            .iter()
            .filter(|spec| {
                spec.env
                    .get("ANTHROPIC_API_KEY")
                    .is_some_and(|value| value == key)
            })
            .map(|spec| spec.env["CLAUDE_CONFIG_DIR"].clone())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let work_homes = homes("fake-work-key");
    let personal_homes = homes("fake-personal-key");
    assert_eq!(work_homes.len(), 1);
    assert_eq!(personal_homes.len(), 1);
    assert_eq!(personal_homes, homes("fake-rotated-key"));
    assert_ne!(work_homes, personal_homes);
    assert!(
        personal_homes
            .first()
            .unwrap()
            .ends_with("bruk.claude/data/config")
    );
    assert_eq!(
        specs.last().unwrap().env["ANTHROPIC_API_KEY"],
        "fake-work-key"
    );
}
