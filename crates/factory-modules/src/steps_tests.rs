//! Workflow step types (`step.type`) through the host, with a fake chat module.

use std::sync::{Arc, Mutex, mpsc};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    StepTypeId,
    agent::UsageReport,
    services::SessionEnvToken,
    settings::{Field, FieldKind, SettingsSchema, SettingsSection},
    steps::{
        StepExecOutcome, StepExecRequest, StepLogEntry, StepLogLevel, StepLogSink, StepPort,
        StepTypeDescriptor, StepValueType, WorkflowStepHandler,
    },
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_secrets::SecretRedactor;
use serde_json::json;

use crate::{
    HostError, MemorySettings, ModuleHost, ModuleHostConfig, SessionEnvironment, SettingsBackend,
    StepRunRequest, lock,
};

const SECRET: &str = "sk-live-STEP-0123456789";
const RUN_SECRET: &str = "ghp_RUN_SECRET_0123456789";

/// What the fake step type does when it runs.
#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Post,
    LeakEverywhere,
    Panic,
    Undeclared,
    Hold,
    WaitForCancel,
    /// Answers with a thousand tokens in and a hundred out on `model`, at `cost` when it's
    /// given.
    Paid {
        model: &'static str,
        cost: Option<u64>,
    },
}

#[derive(Default)]
struct Seen {
    requests: Vec<StepExecRequest>,
    /// The environment the token resolved to during the call.
    env_during: Vec<Option<String>>,
    tokens: Vec<SessionEnvToken>,
}

struct Post {
    id: &'static str,
    behaviour: Mutex<Behaviour>,
    seen: Arc<Mutex<Seen>>,
    stray_field: bool,
    receipts: Receipts,
    hold: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    /// Told when a step waiting for its cancel starts waiting.
    waiting: Mutex<Option<mpsc::Sender<()>>>,
}

impl Post {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            behaviour: Mutex::new(Behaviour::Post),
            seen: Arc::default(),
            stray_field: false,
            receipts: Receipts::default(),
            hold: Mutex::new(None),
            waiting: Mutex::new(None),
        }
    }

    fn behave(&self, behaviour: Behaviour) {
        *lock(&self.behaviour) = behaviour;
    }
}

#[derive(Default)]
struct Receipts(Mutex<Option<Evidence>>);

impl OperationVerifier for Receipts {
    fn lookup(
        &self,
        _id: OperationId,
        _cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        lock(&self.0)
            .clone()
            .map(Some)
            .ok_or_else(|| ModuleError::other("lookup unavailable"))
    }
}

impl WorkflowStepHandler for Post {
    fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
        (*lock(&self.behaviour) == Behaviour::Post)
            .then_some(&self.receipts as &dyn OperationVerifier)
    }

    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::new(self.id).unwrap(), "Post update", "PU")
            .with_subtitle("Posts to a channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message"))
            .with_input(StepPort::new("retries", "Retries", StepValueType::Integer))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let mut section = SettingsSection::new("post", "Post")
            .with_item(Field::new("channel", "Channel", FieldKind::text()).with_required(true))
            .with_item(
                Field::new("message", "Message", FieldKind::text()).with_default(json!("Done")),
            )
            .with_item(Field::new(
                "retries",
                "Retries",
                FieldKind::integer(Some(0), Some(5)),
            ));
        if self.stray_field {
            section = section.with_item(Field::new("colour", "Colour", FieldKind::text()));
        }
        Ok(SettingsSchema::new().with_section(section))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let env = ctx
            .environment()
            .agent_env(&request.env_token)
            .ok()
            .and_then(|env| env.get("API_KEY").map(str::to_owned));
        {
            let mut seen = lock(&self.seen);
            seen.requests.push(request.clone());
            seen.env_during.push(env.clone());
            seen.tokens.push(request.env_token.clone());
        }
        let behaviour = *lock(&self.behaviour);
        match behaviour {
            Behaviour::Post => {
                log.info(&format!(
                    "Posting to {}",
                    request.text_input("channel").unwrap()
                ));
                Ok(StepExecOutcome::succeeded("Posted").with_output("message_id", "m-1"))
            }
            Behaviour::LeakEverywhere => {
                let key = env.unwrap_or_default();
                log.log(StepLogEntry::warning(format!(
                    "using {key} and {RUN_SECRET}"
                )));
                Err(ModuleError::other(format!("the service refused {key}")))
            }
            Behaviour::Undeclared => Ok(StepExecOutcome::succeeded(format!(
                "Posted with {}",
                env.unwrap_or_default()
            ))
            .with_output("message_id", format!("id-{RUN_SECRET}"))
            .with_output("debug", "x")),
            Behaviour::Panic => panic!("the chat service is down"),
            Behaviour::Hold => {
                if let Some((started, release)) = lock(&self.hold).take() {
                    started.send(()).unwrap();
                    release.recv().unwrap();
                }
                Ok(StepExecOutcome::succeeded("Held"))
            }
            Behaviour::WaitForCancel => {
                if let Some(waiting) = lock(&self.waiting).take() {
                    waiting.send(()).unwrap();
                }
                if cancel.wait_timeout(std::time::Duration::from_secs(10)) {
                    return Err(ModuleError::Cancelled);
                }
                Ok(StepExecOutcome::succeeded("Never cancelled"))
            }
            Behaviour::Paid { model, cost } => {
                let mut usage = UsageReport::default()
                    .with_input_tokens(1_000)
                    .with_output_tokens(100)
                    .with_model(model);
                if let Some(cost) = cost {
                    usage = usage.with_cost_micros(cost);
                }
                Ok(StepExecOutcome::succeeded("Answered").with_usage(usage))
            }
        }
    }
}

struct ChatModule {
    id: &'static str,
    listed: Vec<&'static str>,
    handlers: Vec<Arc<Post>>,
}

impl ChatModule {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            listed: vec!["post"],
            handlers: vec![Arc::new(Post::new("post"))],
        }
    }

    fn post(&self) -> Arc<Post> {
        Arc::clone(&self.handlers[0])
    }
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        let mut manifest = ModuleManifest::new(ModuleId::new(self.id).unwrap(), "Chat", "1")
            .with_capability(Capability::AgentEnvironment);
        for id in &self.listed {
            manifest = manifest.with_step_type(StepTypeId::new(*id).unwrap());
        }
        manifest
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        self.handlers
            .iter()
            .map(|handler| Arc::clone(handler) as Arc<dyn WorkflowStepHandler>)
            .collect()
    }
}

fn host(
    settings: Arc<MemorySettings>,
    modules: Vec<Arc<dyn Module>>,
) -> (tempfile::TempDir, ModuleHost) {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules")).with_settings(settings),
        modules,
    );
    (home, host)
}

fn with(value: serde_json::Value) -> factory_module_api::settings::SettingsMap {
    serde_json::from_value(value).unwrap()
}

fn request(value: serde_json::Value) -> StepRunRequest {
    StepRunRequest::new("notify", "/src/api")
        .with_run_id("run-1")
        .with_step_name("Tell the channel")
        .with_inputs(with(value))
        .with_project(Some(7), "api")
        .with_issue_number(Some(42))
        .with_environment(
            SessionEnvironment::new()
                .with_plain_var("TEAM", "core")
                .with_secret("API_KEY", SECRET),
        )
}

#[derive(Default)]
struct Log(Mutex<Vec<StepLogEntry>>);

impl StepLogSink for Log {
    fn log(&self, entry: StepLogEntry) {
        lock(&self.0).push(entry);
    }
}

impl Log {
    fn messages(&self) -> Vec<String> {
        lock(&self.0)
            .iter()
            .map(|entry| entry.message.clone())
            .collect()
    }
}

#[test]
fn step_types_come_from_the_modules_that_are_on() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    // Another module may use the same step type id: workflows name a type with its module's.
    let other = Arc::new(ChatModule::new("acme.other"));
    let settings = Arc::new(MemorySettings::new());
    let (_home, host) = host(settings, vec![chat.clone(), other]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    let types = host.step_types();
    let uses: Vec<&str> = types.iter().map(|info| info.uses.as_str()).collect();
    assert_eq!(uses, ["acme.chat/post", "acme.other/post"]);
    assert_eq!(types[0].module_name, "Chat");
    assert_eq!(types[0].descriptor.title, "Post update");
    assert!(types[0].schema.field("channel").is_some());
    assert_eq!(
        host.step_type(" acme.chat/post ").unwrap().uses,
        "acme.chat/post"
    );
    assert!(host.step_type("acme.chat/other").is_none());

    host.set_module_enabled("acme.chat", false).unwrap();
    assert_eq!(host.step_types().len(), 1);
    assert!(host.step_type("acme.chat/post").is_none());
    assert_eq!(
        host.module_for_step_type("acme.chat/post")
            .unwrap()
            .manifest
            .name,
        "Chat"
    );
    let off = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })),
            &Log::default(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        off,
        HostError::ModuleOff {
            module: "Chat".to_owned()
        }
    );
    assert_eq!(
        host.run_step(
            "acme.nope/post",
            request(json!({})),
            &Log::default(),
            &CancelToken::new()
        )
        .unwrap_err()
        .to_string(),
        "no module provides the step type `acme.nope/post`"
    );
    assert!(lock(&chat.post().seen).requests.is_empty());

    host.set_module_enabled("acme.chat", true).unwrap();
    assert_eq!(host.step_types().len(), 2);
}

#[test]
fn the_host_refuses_step_types_that_do_not_match_the_manifest_or_their_form() {
    let mut unlisted = ChatModule::new("acme.unlisted");
    unlisted.listed.clear();
    let mut missing = ChatModule::new("acme.missing");
    missing.handlers.clear();
    let mut twice = ChatModule::new("acme.twice");
    twice.handlers.push(Arc::new(Post::new("post")));
    let mut stray = ChatModule::new("acme.stray");
    stray.handlers = vec![Arc::new(Post {
        stray_field: true,
        ..Post::new("post")
    })];
    let (_home, host) = host(
        Arc::new(MemorySettings::new()),
        vec![
            Arc::new(unlisted),
            Arc::new(missing),
            Arc::new(twice),
            Arc::new(stray),
        ],
    );
    let errors: Vec<String> = host
        .failures()
        .iter()
        .map(|failure| failure.error.to_string())
        .collect();
    assert_eq!(
        errors,
        [
            "module `acme.unlisted` returns step type `post`, which its manifest doesn't list",
            "module `acme.missing` lists step type `post` but doesn't return it",
            "module `acme.twice` returns step type `post` twice",
            "module `acme.stray`: the form of step type `post` has the field `colour`, which isn't one of its inputs",
        ]
    );
    assert!(host.step_types().is_empty());
}

#[test]
fn a_step_gets_prepared_inputs_and_an_environment_token_good_only_for_the_call() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    let log = Log::default();
    let outcome = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#builds", "retries": "2" })),
            &log,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(outcome.is_success());
    assert_eq!(outcome.outputs["message_id"], "m-1");
    assert_eq!(log.messages(), ["Posting to #builds"]);

    let post = chat.post();
    let seen = lock(&post.seen);
    let sent = &seen.requests[0];
    assert_eq!(sent.step_id, "notify");
    assert_eq!(sent.step_name, "Tell the channel");
    assert_eq!(sent.run_id, "run-1");
    assert_eq!(sent.project_id, Some(7));
    assert_eq!(sent.issue_number, Some(42));
    // Text written for a whole number is read as one, and the form's default fills a gap.
    assert_eq!(
        sent.inputs,
        with(json!({ "channel": "#builds", "message": "Done", "retries": 2 }))
    );
    assert_eq!(seen.env_during[0].as_deref(), Some(SECRET));
    // The token is retired once the step is done.
    assert!(
        host.shared
            .sessions
            .resolve(&ModuleId::from_static("acme.chat"), &seen.tokens[0])
            .is_none()
    );
}

#[test]
fn a_step_whose_inputs_do_not_fit_fails_without_reaching_the_module() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    let err = host
        .run_step(
            "acme.chat/post",
            request(json!({ "retries": 9, "colour": "red" })),
            &Log::default(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the inputs of this Post update step don't fit it: channel is required; retries has to be at most 5; colour isn't an input of Post update"
    );
    assert!(lock(&chat.post().seen).requests.is_empty());
}

#[test]
fn the_runs_secrets_are_removed_from_the_log_the_outcome_and_the_error() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    let run_redactor = Arc::new(SecretRedactor::from_raw_pairs([
        ("API_KEY".to_owned(), SECRET.to_owned()),
        ("internal".to_owned(), RUN_SECRET.to_owned()),
    ]));

    chat.post().behave(Behaviour::LeakEverywhere);
    let log = Log::default();
    let err = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })).with_redactor(run_redactor.clone()),
            &log,
            &CancelToken::new(),
        )
        .unwrap_err()
        .to_string();
    assert!(!err.contains(SECRET), "{err}");
    assert!(err.starts_with("the service refused "), "{err}");
    let lines = log.messages().join("\n");
    assert!(!lines.contains(SECRET), "{lines}");
    assert!(!lines.contains(RUN_SECRET), "{lines}");
    assert_eq!(lock(&log.0)[0].level, StepLogLevel::Warning);

    chat.post().behave(Behaviour::Undeclared);
    let log = Log::default();
    let outcome = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })).with_redactor(run_redactor),
            &log,
            &CancelToken::new(),
        )
        .unwrap();
    assert!(!outcome.summary.contains(SECRET), "{}", outcome.summary);
    assert!(!outcome.outputs["message_id"].contains(RUN_SECRET));
    // Outputs the step type doesn't declare are left out, and the log says so.
    assert!(!outcome.outputs.contains_key("debug"));
    assert_eq!(
        log.messages(),
        ["Post update gave the output `debug`, which it doesn't declare, so Bruk left it out."]
    );
    // The run's redactor is live only while the step runs.
    assert!(
        host.shared
            .redactors
            .redact(RUN_SECRET)
            .contains(RUN_SECRET)
    );
}

#[test]
fn a_panicking_step_fails_without_taking_bruk_down() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    chat.post().behave(Behaviour::Panic);
    let err = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })),
            &Log::default(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "the module panicked while running a workflow step"
    );
    chat.post().behave(Behaviour::Post);
    assert!(
        host.run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })),
            &Log::default(),
            &CancelToken::new()
        )
        .is_ok()
    );
}

#[test]
fn a_module_cannot_be_turned_off_while_one_of_its_steps_runs() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let settings = Arc::new(MemorySettings::new());
    let (_home, host) = host(settings.clone(), vec![chat.clone()]);
    let host = Arc::new(host);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&chat.post().hold) = Some((started_tx, release_rx));
    chat.post().behave(Behaviour::Hold);

    let running = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            host.run_step(
                "acme.chat/post",
                request(json!({ "channel": "#a" })),
                &Log::default(),
                &CancelToken::new(),
            )
        })
    };
    started_rx.recv().unwrap();
    assert!(matches!(
        host.set_module_enabled("acme.chat", false),
        Err(HostError::ModuleBusy { .. })
    ));
    assert!(
        !settings
            .disabled_modules()
            .unwrap()
            .contains(&ModuleId::from_static("acme.chat"))
    );
    release_tx.send(()).unwrap();
    assert_eq!(running.join().unwrap().unwrap().summary, "Held");
    host.set_module_enabled("acme.chat", false).unwrap();
}

#[test]
fn usage_a_step_reports_is_passed_on_with_only_the_cost_it_reported() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    let run = |behaviour| {
        chat.post().behave(behaviour);
        host.run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })),
            &Log::default(),
            &CancelToken::new(),
        )
        .unwrap()
        .usage
        .unwrap()
    };

    // A cost the step reports stands, billed.
    let billed = run(Behaviour::Paid {
        model: "gpt-5.4",
        cost: Some(1_234),
    });
    assert_eq!(billed.cost_micros, Some(1_234));
    assert!(!billed.cost_is_estimate);

    // Tokens alone keep no cost, whatever the model, never a made-up zero or an estimate: Bruk
    // has no price list.
    for model in ["gpt-5.4", "acme/unknown-model"] {
        let tokens_only = run(Behaviour::Paid { model, cost: None });
        assert_eq!(tokens_only.cost_micros, None, "{model}");
        assert!(!tokens_only.cost_is_estimate, "{model}");
        assert_eq!(tokens_only.total_tokens(), 1_100, "{model}");
    }
}

#[test]
fn stopping_the_run_cancels_the_step() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    chat.post().behave(Behaviour::WaitForCancel);
    let (waiting_tx, waiting) = mpsc::channel();
    *lock(&chat.post().waiting) = Some(waiting_tx);
    let cancel = CancelToken::new();
    // Stopped once the step waits.
    let stopper = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            waiting
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            cancel.cancel();
        })
    };
    let err = host
        .run_step(
            "acme.chat/post",
            request(json!({ "channel": "#a" })),
            &Log::default(),
            &cancel,
        )
        .unwrap_err();
    stopper.join().unwrap();
    assert!(err.is_cancelled(), "{err}");
}

#[test]
fn verification_reads_only_matching_step_receipts() {
    let chat = Arc::new(ChatModule::new("acme.chat"));
    let (_home, host) = host(Arc::new(MemorySettings::new()), vec![chat.clone()]);
    let id = OperationId::from_digest([42; 32]);
    let cancel = CancelToken::new();
    let post = chat.post();
    let lookup = || host.verify_step("acme.chat/post", id, &cancel);
    host.run_step(
        "acme.chat/post",
        request(json!({"channel":"#builds"})).with_operation_id(id),
        &Log::default(),
        &cancel,
    )
    .unwrap();
    assert_eq!(lock(&post.seen).requests[0].operation_id, Some(id));
    assert!(
        lookup().is_none(),
        "a lookup error cannot prove execution failure"
    );
    let receipt = Evidence::new(
        id,
        Verification::Completed(
            json!({"output":"Posted","message_id":"m-1","status":"ok","exit_code":0}),
        ),
    );
    *lock(&post.receipts.0) = Some(receipt.clone());
    assert_eq!(lookup(), Some(receipt));
    assert!(
        host.verify_step("acme.chat/post", OperationId::from_digest([1; 32]), &cancel)
            .is_none()
    );
    post.behave(Behaviour::Panic);
    assert!(lookup().is_none(), "unsupported");
    post.behave(Behaviour::Post);
    let _lease = host.shared.redactors.register(Arc::new(
        SessionEnvironment::new()
            .with_secret("API_KEY", SECRET)
            .redactor(),
    ));
    *lock(&post.receipts.0) = Some(Evidence::new(
        id,
        Verification::Completed(json!({"nested":{"type":SECRET}})),
    ));
    assert!(lookup().is_none());
    host.set_module_enabled("acme.chat", false).unwrap();
    assert!(lookup().is_none());
    assert_eq!(lock(&post.seen).requests.len(), 1);
}
