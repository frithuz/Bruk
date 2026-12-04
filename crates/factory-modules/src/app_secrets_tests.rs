//! Bruk's own credentials and the app secrets it has read, removed from everything a module says
//! (BRUK-145): its log lines, notifications, errors, command messages, views and step output.

use std::sync::{Arc, Mutex, OnceLock};

use factory_module_api::{
    CancelToken, Capability, CommandId, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, StepTypeId, ViewId,
    commands::{
        CommandContext, CommandContribution, CommandHandler, CommandOutcome, CommandRequest,
        CommandSource, View,
    },
    services::{LogLevel, Notification},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogEntry, StepLogSink, StepPort, StepTypeDescriptor,
        WorkflowStepHandler,
    },
    views::{
        Text, ViewAction, ViewActionOutcome, ViewContribution, ViewDocument, ViewNode,
        ViewProvider, ViewRequest,
    },
};
use factory_secrets::{
    CancellationToken, EnvScope, Exposure, HandledSecrets, MemoryStore, RunSecretsCache,
    SecretKind, SecretRecord, SecretResolver, SecretStore, SecretsMetadataSnapshot, Sharing,
};

use crate::{
    MemorySettings, ModuleHost, ModuleHostConfig, StepRunRequest, internal_credentials_redactor,
    lock,
};

/// `GH_TOKEN` and a 1Password token in Bruk's environment.
const GH_TOKEN: &str = "ghp_internal_0123456789abcdef";
const OP_TOKEN: &str = "ops_service_account_0123456789";
/// An app secret (Settings › Secrets) Bruk reads for a run.
const APP_SECRET: &str = "sk-app-deploy-0123456789";

const TARGET: &str = "bruk::module::acme.leaky";

/// Every secret, for a module to say.
fn leaks() -> String {
    format!("{GH_TOKEN} {OP_TOKEN} {APP_SECRET}")
}

#[track_caller]
fn assert_removed(what: &str, text: &str) {
    for secret in [GH_TOKEN, OP_TOKEN, APP_SECRET] {
        assert!(!text.contains(secret), "{what} shows a secret: {text}");
    }
    assert!(text.contains("[secret:"), "{what} says nothing: {text}");
}

/// What modules log under [`TARGET`], caught for the test.
struct Caught;

static CAUGHT: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOGGER: Caught = Caught;

impl log::Log for Caught {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target() == TARGET
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            lock(&CAUGHT).push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

/// Catches what's logged under [`TARGET`], once for the whole test binary. Nothing else in it
/// sets a logger.
fn catch_logs() {
    static CATCHING: OnceLock<()> = OnceLock::new();
    CATCHING.get_or_init(|| {
        log::set_logger(&LOGGER).expect("another logger is set");
        log::set_max_level(log::LevelFilter::Trace);
    });
}

fn say() -> CommandId {
    CommandId::from_static("say")
}

fn fail() -> CommandId {
    CommandId::from_static("fail")
}

/// A module that says every secret wherever it can.
#[derive(Default)]
struct Leaky {
    ctx: Mutex<Option<ModuleContext>>,
}

impl Leaky {
    fn ctx(&self) -> ModuleContext {
        lock(&self.ctx).clone().unwrap()
    }
}

impl Module for Leaky {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.leaky"), "Leaky", "1")
            .with_capability(Capability::Notifications)
            .with_command(CommandContribution::new(say(), "Say"))
            .with_command(CommandContribution::new(fail(), "Fail"))
            .with_view(ViewContribution::new(ViewId::from_static("panel"), "Panel"))
            .with_step_type(StepTypeId::from_static("say"))
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        *lock(&self.ctx) = Some(ctx.clone());
        Ok(())
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(Says))
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Says))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(Says)]
    }
}

struct Says;

impl CommandHandler for Says {
    fn run_command(
        &self,
        _ctx: &ModuleContext,
        request: CommandRequest,
        _cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        if request.command == fail() {
            return Err(ModuleError::other(format!(
                "the service refused {}",
                leaks()
            )));
        }
        Ok(CommandOutcome::done().with_message(format!("Deployed with {}", leaks())))
    }
}

impl ViewProvider for Says {
    fn render_view(
        &self,
        _ctx: &ModuleContext,
        _request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        Ok(ViewDocument::new().with_node(Text::new(format!("Tokens: {}", leaks()))))
    }

    fn on_view_action(
        &self,
        _ctx: &ModuleContext,
        _action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        Ok(ViewActionOutcome::refresh())
    }
}

impl WorkflowStepHandler for Says {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("say"), "Say", "SY")
            .with_output(StepPort::text("said", "Said"))
    }

    fn execute(
        &self,
        _ctx: &ModuleContext,
        _request: StepExecRequest,
        log: &dyn StepLogSink,
        _cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        log.log(StepLogEntry::warning(format!("using {}", leaks())));
        Ok(StepExecOutcome::succeeded(format!("Said {}", leaks())).with_output("said", leaks()))
    }
}

#[derive(Default)]
struct StepLog(Mutex<Vec<StepLogEntry>>);

impl StepLogSink for StepLog {
    fn log(&self, entry: StepLogEntry) {
        lock(&self.0).push(entry);
    }
}

#[test]
fn bruks_own_credentials_and_the_app_secrets_it_read_are_removed_from_all_a_module_says() {
    catch_logs();
    let home = tempfile::tempdir().unwrap();
    let handled = HandledSecrets::new();
    let module = Arc::new(Leaky::default());
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_settings(Arc::new(MemorySettings::new()))
            .with_app_redactor(Arc::new(internal_credentials_redactor(
                [
                    ("GH_TOKEN", GH_TOKEN),
                    ("OP_SERVICE_ACCOUNT_TOKEN", OP_TOKEN),
                    ("PATH", "/usr/bin:/bin"),
                ]
                .map(|(name, value)| (name.to_owned(), value.to_owned())),
            )))
            .with_handled_secrets(Arc::clone(&handled)),
        vec![Arc::clone(&module) as Arc<dyn Module>],
    );
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    // Bruk reads an app secret for a run once the host is up.
    let record = SecretRecord::new_keychain(
        "DEPLOY_TOKEN",
        SecretKind::Env {
            scope: EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            exposure: Exposure::AgentAndSteps,
        },
        0,
    );
    let store = Arc::new(MemoryStore::new());
    store
        .set(
            &format!("db1:{}", record.id),
            "label",
            &secrecy::SecretString::from(APP_SECRET.to_owned()),
        )
        .unwrap();
    let resolver = SecretResolver::new(
        store,
        SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![record],
            ..Default::default()
        },
    )
    .with_handled_secrets(handled);
    let run =
        resolver.resolve_for_execution(7, &mut RunSecretsCache::new(), &CancellationToken::new());
    assert!(
        run.values.contains_key("DEPLOY_TOKEN"),
        "{:?}",
        run.failures
    );

    // A log line.
    let ctx = module.ctx();
    ctx.log().log(LogLevel::Warn, "deploys", &leaks());
    let logged = lock(&CAUGHT).join("\n");
    assert!(logged.starts_with("[deploys] "), "{logged}");
    assert_removed("the log line", &logged);

    // A notification.
    ctx.notifications()
        .notify(
            Notification::new("leak", format!("Deploy failed: {}", leaks()), leaks())
                .with_inbox_setup(true),
        )
        .unwrap();
    let items = host.setup_items();
    assert_eq!(items.len(), 1);
    assert_removed("the notification's title", &items[0].notification.title);
    assert_removed("the notification's body", &items[0].notification.body);

    // A command's message, and its error.
    let command = |id: CommandId| {
        host.run_command(
            "acme.leaky",
            CommandRequest::new(id, CommandSource::Palette, CommandContext::default()),
            &CancelToken::new(),
        )
    };
    let outcome = command(say()).unwrap();
    assert_removed("the command's message", &outcome.message.unwrap());
    let err = command(fail()).unwrap_err().to_string();
    assert!(err.contains("the service refused"), "{err}");
    assert_removed("the command's error", &err);

    // A view.
    let document = host
        .render_view(
            "acme.leaky",
            ViewRequest::new(
                ViewId::from_static("panel"),
                CommandContext::new(View::Dashboard),
            ),
        )
        .unwrap();
    let shown: Vec<String> = document
        .nodes
        .iter()
        .filter_map(|node| match node {
            ViewNode::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(shown.len(), 1);
    assert_removed("the view", &shown[0]);

    // A step's log, summary and outputs.
    let log = StepLog::default();
    let outcome = host
        .run_step(
            "acme.leaky/say",
            StepRunRequest::new("say", "/src/api"),
            &log,
            &CancelToken::new(),
        )
        .unwrap();
    let lines: Vec<String> = lock(&log.0)
        .iter()
        .map(|entry| entry.message.clone())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_removed("the step's log", &lines[0]);
    assert_removed("the step's summary", &outcome.summary);
    assert_removed("the step's output", &outcome.outputs["said"]);
}
