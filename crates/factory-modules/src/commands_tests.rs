//! Commands (`command`) and the window chrome that runs them, through the host.

use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use factory_module_api::{
    CancelToken, CommandId, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    StatusBarItemId, ToolbarItemId,
    commands::{
        CommandContext, CommandContribution, CommandHandler, CommandOutcome, CommandRequest,
        CommandSource, MenuItemContribution, ModuleMenu, ProjectRef, StatusBarItemContribution,
        ToolbarItemContribution, View, When,
    },
};
use factory_secrets::SecretRedactor;

use crate::{HostError, MemorySettings, ModuleHost, ModuleHostConfig, lock};

const SECRET: &str = "sk-live-COMMAND-0123456789";

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Answer,
    Leak,
    Fail,
    Panic,
    Hold,
    WaitForCancel,
}

struct Deploys {
    behaviour: Mutex<Behaviour>,
    seen: Mutex<Vec<CommandRequest>>,
    hold: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    /// Told when a command waiting for its cancel starts waiting.
    waiting: Mutex<Option<mpsc::Sender<()>>>,
}

impl Deploys {
    fn new() -> Self {
        Self {
            behaviour: Mutex::new(Behaviour::Answer),
            seen: Mutex::default(),
            hold: Mutex::new(None),
            waiting: Mutex::new(None),
        }
    }

    fn behave(&self, behaviour: Behaviour) {
        *lock(&self.behaviour) = behaviour;
    }
}

impl CommandHandler for Deploys {
    fn run_command(
        &self,
        _ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        lock(&self.seen).push(request.clone());
        match *lock(&self.behaviour) {
            Behaviour::Answer => Ok(CommandOutcome::done()
                .with_message(format!("Ran {} from {:?}", request.command, request.source))),
            Behaviour::Leak => Ok(CommandOutcome::done().with_message(format!("Used {SECRET}"))),
            Behaviour::Fail => Err(ModuleError::other(format!("the service refused {SECRET}"))),
            Behaviour::Panic => panic!("the deploy service is down"),
            Behaviour::Hold => {
                if let Some((started, release)) = lock(&self.hold).take() {
                    started.send(()).unwrap();
                    release.recv().unwrap();
                }
                Ok(CommandOutcome::done())
            }
            Behaviour::WaitForCancel => {
                if let Some(waiting) = lock(&self.waiting).take() {
                    waiting.send(()).unwrap();
                }
                if cancel.wait_timeout(Duration::from_secs(10)) {
                    return Err(ModuleError::Cancelled);
                }
                Ok(CommandOutcome::done())
            }
        }
    }
}

struct DeployModule {
    id: &'static str,
    handler: Option<Arc<Deploys>>,
    commands: bool,
}

impl DeployModule {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            handler: Some(Arc::new(Deploys::new())),
            commands: true,
        }
    }

    fn handler(&self) -> Arc<Deploys> {
        Arc::clone(self.handler.as_ref().unwrap())
    }
}

fn sync() -> CommandId {
    CommandId::from_static("sync")
}

impl Module for DeployModule {
    fn manifest(&self) -> ModuleManifest {
        let manifest = ModuleManifest::new(ModuleId::new(self.id).unwrap(), "Deploy Watch", "1");
        if !self.commands {
            return manifest;
        }
        manifest
            .with_command(
                CommandContribution::new(sync(), "Sync Deploy Status")
                    .with_when(When::has_selected_project()),
            )
            .with_menu_item(MenuItemContribution::new(ModuleMenu::Project, sync()))
            .with_toolbar_item(ToolbarItemContribution::button(
                ToolbarItemId::from_static("sync"),
                "Sync",
                sync(),
            ))
            .with_statusbar_item(
                StatusBarItemContribution::new(
                    StatusBarItemId::from_static("status"),
                    "Deploys OK",
                )
                .with_command(sync()),
            )
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        self.handler
            .as_ref()
            .map(|handler| Arc::clone(handler) as Arc<dyn CommandHandler>)
    }
}

/// A module with nothing for the window.
struct Quiet;

impl Module for Quiet {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.quiet"), "Quiet", "1").with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn factory_module_api::ModuleSettingsHandler>> {
        struct Pane;
        impl factory_module_api::ModuleSettingsHandler for Pane {
            fn settings_schema(
                &self,
                _ctx: &ModuleContext,
            ) -> Result<factory_module_api::settings::SettingsSchema, ModuleError> {
                Ok(factory_module_api::settings::SettingsSchema::new())
            }
        }
        Some(Arc::new(Pane))
    }
}

fn host(modules: Vec<Arc<dyn Module>>) -> (tempfile::TempDir, ModuleHost) {
    let home = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(
        ModuleHostConfig::new(home.path().join("modules"))
            .with_settings(Arc::new(MemorySettings::new())),
        modules,
    );
    (home, host)
}

fn request(source: CommandSource) -> CommandRequest {
    CommandRequest::new(
        sync(),
        source,
        CommandContext::new(View::WorkQueue)
            .with_projects(true)
            .with_project(ProjectRef::new(7, "api")),
    )
}

#[test]
fn queued_commands_keep_their_selected_handler_until_run_or_dropped() {
    let module = Arc::new(DeployModule::new("acme.deploy"));
    let (_home, host) = host(vec![module.clone()]);
    let host = Arc::new(host);
    let prepare = || {
        host.prepare_command("acme.deploy", request(CommandSource::Toolbar))
            .unwrap()
    };
    let job = prepare();
    let second = prepare();
    assert!(lock(&module.handler().seen).is_empty());
    assert!(matches!(
        host.set_module_enabled("acme.deploy", false),
        Err(HostError::ModuleBusy { .. })
    ));
    job().unwrap();
    drop(second);
    assert_eq!(
        *lock(&module.handler().seen),
        [request(CommandSource::Toolbar)]
    );
    host.set_module_enabled("acme.deploy", false).unwrap();
    host.set_module_enabled("acme.deploy", true).unwrap();
    let abandoned = prepare();
    host.shutdown();
    assert!(abandoned().unwrap_err().is_cancelled());
    assert_eq!(lock(&module.handler().seen).len(), 1);
}

#[test]
fn chrome_comes_from_the_modules_that_are_on() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let (_home, host) = host(vec![Arc::new(Quiet), deploys]);
    assert!(host.failures().is_empty(), "{:?}", host.failures());

    let chrome = host.chrome();
    assert_eq!(chrome.len(), 1, "a module with no chrome isn't listed");
    assert_eq!(chrome[0].module_id, "acme.deploy");
    assert_eq!(chrome[0].module_name, "Deploy Watch");
    assert_eq!(chrome[0].commands.len(), 1);
    assert_eq!(
        chrome[0].command("sync").unwrap().title,
        "Sync Deploy Status"
    );
    assert_eq!(chrome[0].menu_items[0].menu, ModuleMenu::Project);
    assert_eq!(chrome[0].toolbar_items.len(), 1);
    assert_eq!(chrome[0].statusbar_items[0].text, "Deploys OK");

    host.set_module_enabled("acme.deploy", false).unwrap();
    assert!(host.chrome().is_empty());
    assert!(matches!(
        host.run_command("acme.deploy", request(CommandSource::Palette), &CancelToken::new()),
        Err(HostError::ModuleOff { module }) if module == "Deploy Watch"
    ));
    host.set_module_enabled("acme.deploy", true).unwrap();
    assert_eq!(host.chrome().len(), 1);
}

#[test]
fn a_module_must_return_a_command_handler_exactly_when_it_lists_commands() {
    let mut missing = DeployModule::new("acme.missing");
    missing.handler = None;
    let mut stray = DeployModule::new("acme.stray");
    stray.commands = false;
    let (_home, host) = host(vec![Arc::new(missing), Arc::new(stray)]);
    let failures: Vec<String> = host
        .failures()
        .iter()
        .map(|failure| failure.error.to_string())
        .collect();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert!(
        failures[0]
            .contains("module `acme.missing` lists commands but doesn't return a command handler"),
        "{failures:?}"
    );
    assert!(
        failures[1].contains(
            "module `acme.stray` returns a command handler, but its manifest lists no commands"
        ),
        "{failures:?}"
    );
    assert!(host.chrome().is_empty());
}

#[test]
fn commands_run_with_what_the_window_showed_and_say_what_they_did() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let handler = deploys.handler();
    let (_home, host) = host(vec![deploys]);

    let outcome = host
        .run_command(
            "acme.deploy",
            request(CommandSource::StatusBar),
            &CancelToken::new(),
        )
        .unwrap();
    assert_eq!(outcome.message.as_deref(), Some("Ran sync from StatusBar"));
    let seen = lock(&handler.seen).clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].source, CommandSource::StatusBar);
    assert_eq!(seen[0].context.view, View::WorkQueue);
    assert_eq!(seen[0].context.project.as_ref().unwrap().name, "api");

    assert!(matches!(
        host.run_command(
            "acme.deploy",
            CommandRequest::new(
                CommandId::from_static("deploy"),
                CommandSource::Palette,
                CommandContext::default()
            ),
            &CancelToken::new()
        ),
        Err(HostError::UnknownCommand(command)) if command == "acme.deploy/deploy"
    ));
    assert!(matches!(
        host.run_command("acme.nowhere", request(CommandSource::Palette), &CancelToken::new()),
        Err(HostError::UnknownModule(module)) if module == "acme.nowhere"
    ));
    assert_eq!(
        lock(&handler.seen).len(),
        1,
        "refused commands never reach the module"
    );
}

#[test]
fn secrets_are_removed_from_what_a_command_says_and_its_errors() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let handler = deploys.handler();
    let (_home, host) = host(vec![deploys]);
    host.set_app_redactor(Some(Arc::new(SecretRedactor::from_raw_pairs([(
        "DEPLOY_TOKEN".to_owned(),
        SECRET.to_owned(),
    )]))));

    handler.behave(Behaviour::Leak);
    let outcome = host
        .run_command(
            "acme.deploy",
            request(CommandSource::Menu),
            &CancelToken::new(),
        )
        .unwrap();
    let message = outcome.message.unwrap();
    assert!(!message.contains(SECRET), "{message}");

    handler.behave(Behaviour::Fail);
    let err = host
        .run_command(
            "acme.deploy",
            request(CommandSource::Menu),
            &CancelToken::new(),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("the service refused"), "{err}");
    assert!(!err.contains(SECRET), "{err}");

    handler.behave(Behaviour::Panic);
    let err = host
        .run_command(
            "acme.deploy",
            request(CommandSource::Menu),
            &CancelToken::new(),
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("the module panicked while running a command"),
        "{err}"
    );
}

#[test]
fn a_module_cant_be_turned_off_while_its_command_runs() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let handler = deploys.handler();
    let (_home, host) = host(vec![deploys]);
    let host = Arc::new(host);
    handler.behave(Behaviour::Hold);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *lock(&handler.hold) = Some((started_tx, release_rx));

    let running = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            host.run_command(
                "acme.deploy",
                request(CommandSource::Toolbar),
                &CancelToken::new(),
            )
        })
    };
    started_rx.recv().unwrap();
    assert!(matches!(
        host.set_module_enabled("acme.deploy", false),
        Err(HostError::ModuleBusy { .. })
    ));
    release_tx.send(()).unwrap();
    running.join().unwrap().unwrap();
    host.set_module_enabled("acme.deploy", false).unwrap();
}

#[test]
fn shutting_down_cancels_the_commands_still_running() {
    let deploys = Arc::new(DeployModule::new("acme.deploy"));
    let handler = deploys.handler();
    let (_home, host) = host(vec![deploys]);
    let host = Arc::new(host);
    handler.behave(Behaviour::WaitForCancel);
    let (waiting_tx, waiting) = mpsc::channel();
    *lock(&handler.waiting) = Some(waiting_tx);

    let running = {
        let host = Arc::clone(&host);
        std::thread::spawn(move || {
            host.run_command(
                "acme.deploy",
                request(CommandSource::Shortcut),
                &CancelToken::new(),
            )
        })
    };
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    host.shutdown();
    let result = running.join().unwrap();
    assert!(
        result.as_ref().is_err_and(HostError::is_cancelled),
        "{result:?}"
    );
    assert!(matches!(
        host.run_command(
            "acme.deploy",
            request(CommandSource::Palette),
            &CancelToken::new()
        ),
        Err(HostError::ShutDown)
    ));
}
