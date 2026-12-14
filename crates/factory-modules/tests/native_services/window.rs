//! Exercise the window's public host calls against the same in-process and SDK module.
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
};

use factory_module_api::{
    CancelToken, Capability, CommandId, Module, ModuleContext, ModuleError, ModuleId,
    ModuleManifest, ModuleSettingsHandler, StatusBarItemId, ToolbarItemId, ViewId,
    commands::{
        CommandContext, CommandContribution, CommandHandler, CommandOutcome, CommandRequest,
        CommandSource, KeyShortcut, MenuItemContribution, ModuleMenu, ProjectRef, RunState,
        SelectedStep, StatusBarItemContribution, ToolbarItemContribution, View, When,
    },
    services::SettingsScope,
    settings::{
        Field, FieldKind, FieldProblem, SettingAction, SettingActionOutcome, SettingsMap,
        SettingsSchema, SettingsSection,
    },
    views::{Text, ViewContribution, ViewDocument, ViewProvider, ViewRequest},
};
use factory_modules::{
    HostError, ModuleChrome, ModuleHost, ModuleHostConfig, ViewRefreshSink, packages::AccessError,
};
use serde_json::json;

use super::{PROJECT, WAIT, Window, assert_redacted, install, start_peer};

const ID: &str = "acme.window";

fn selection() -> CommandContext {
    CommandContext::new(View::WorkflowRun)
        .with_projects(true)
        .with_project(ProjectRef::new(7, "Demo"))
        .with_run_state(RunState::Running)
        .with_step(SelectedStep::new("build", "Build").with_number(3))
}

pub(super) struct Probe;

impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        let sync = CommandId::from_static("sync");
        let detail = ViewId::from_static("detail");
        let mut manifest = ModuleManifest::new(ModuleId::from_static(ID), "Deploys", "1")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_settings_pane()
            .with_command(
                CommandContribution::new(sync.clone(), "Sync")
                    .with_when(When::has_selected_project())
                    .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
            )
            .with_command(
                CommandContribution::new(CommandId::from_static("watch"), "Watch")
                    .with_shortcut(KeyShortcut::parse("mod+k").unwrap()),
            )
            .with_toolbar_item(
                ToolbarItemContribution::button(
                    ToolbarItemId::from_static("sync"),
                    "Sync",
                    sync.clone(),
                )
                .with_when(When::view(View::WorkflowRun)),
            )
            .with_statusbar_item(
                StatusBarItemContribution::new(StatusBarItemId::from_static("sync"), "Sync")
                    .with_command(sync.clone()),
            )
            .with_view(ViewContribution::new(detail.clone(), "Details"))
            .with_statusbar_item(
                StatusBarItemContribution::new(StatusBarItemId::from_static("info"), "Details")
                    .with_view(detail),
            );
        for menu in ModuleMenu::ALL {
            manifest = manifest.with_menu_item(MenuItemContribution::new(menu, sync.clone()));
        }
        manifest
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(Pane(Mutex::new("Unchecked".into()))))
    }

    fn command_handler(&self) -> Option<Arc<dyn CommandHandler>> {
        Some(Arc::new(Probe))
    }

    fn view_provider(&self) -> Option<Arc<dyn ViewProvider>> {
        Some(Arc::new(Probe))
    }
}

struct Pane(Mutex<String>);

impl ModuleSettingsHandler for Pane {
    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("account", self.0.lock().unwrap().clone())
                .with_item(Field::new("name", "Account", FieldKind::text()).with_required(true))
                .with_item(Field::new("key", "Key", FieldKind::secret_picker()))
                .with_item(SettingAction::new("check", "Check account")),
        ))
    }

    fn validate_settings(
        &self,
        _: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        if values["name"] == "reserved" {
            return Ok(vec![FieldProblem::new("name", "Already taken")]);
        }
        Ok(vec![])
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        assert_eq!(action, "check");
        let key = ctx
            .secrets()
            .get_picked(values["key"].as_str().unwrap())?
            .unwrap();
        let name = values["name"].as_str().unwrap();
        if name == "offline" {
            return Err(ModuleError::invalid_input(format!(
                "Rejected {}",
                key.expose()
            )));
        }
        *self.0.lock().unwrap() = format!("Checked {name}");
        Ok(SettingActionOutcome::RefreshSchema)
    }
}

impl CommandHandler for Probe {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        assert_eq!(request.context, selection());
        if request.command == "watch" {
            let view = ViewId::from_static("detail");
            ctx.ui_refresh().refresh_view(&view)?;
            if cancel.wait_timeout(WAIT * 2) {
                ctx.ui_refresh().refresh_view(&view)?;
                return Err(ModuleError::Cancelled);
            }
            return Err(ModuleError::other("Watch was never cancelled"));
        }
        assert_eq!(request.command, "sync");
        let key = ctx.secrets().get_picked("project-key")?.unwrap();
        Ok(CommandOutcome::done().with_message(format!(
            "{:?} used {}",
            request.source,
            key.expose()
        )))
    }
}

impl ViewProvider for Probe {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        assert_eq!(request.context, selection());
        assert_eq!(request.view, "detail");
        let key = ctx.secrets().get_picked("project-key")?.unwrap();
        Ok(ViewDocument::new().with_node(Text::new(format!("Details {}", key.expose()))))
    }
}

struct Refresh(mpsc::Sender<()>);

impl ViewRefreshSink for Refresh {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId) {
        assert_eq!(module.as_str(), ID);
        assert_eq!(view.as_str(), "detail");
        self.0.send(()).unwrap();
    }
}

fn settings(host: &ModuleHost) -> SettingsSchema {
    let form =
        |name| SettingsMap::from([("name".into(), json!(name)), ("key".into(), json!("key"))]);
    let schema = host.module_settings_schema(ID).unwrap();
    assert_eq!(schema.sections[0].title, "Unchecked");
    assert_eq!(
        schema.field("key").unwrap().kind,
        FieldKind::secret_picker()
    );
    host.save_module_settings(ID, &form("saved")).unwrap();
    assert!(matches!(
        host.save_module_settings(ID, &form("")),
        Err(HostError::InvalidSettings(_))
    ));
    assert_eq!(
        host.save_module_settings(ID, &form("reserved")),
        Err(HostError::InvalidSettings(vec![FieldProblem::new(
            "name",
            "Already taken"
        )]))
    );

    // A saved reference alone gives no access. Actions receive the unsaved form.
    let check = |name| host.invoke_module_setting_action(ID, "check", &form(name));
    assert!(matches!(
        check("draft"),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    host.set_picked_secret(
        &ModuleId::from_static(ID),
        SettingsScope::Global,
        "key",
        Some("key"),
    )
    .unwrap();
    let error = check("offline").unwrap_err();
    assert!(
        matches!(&error, HostError::Module(ModuleError::InvalidInput { message }) if message.starts_with("Rejected "))
    );
    assert_redacted(&format!("{error:?}"));
    assert_eq!(check("draft"), Ok(SettingActionOutcome::RefreshSchema));
    let updated = host.module_settings_schema(ID).unwrap();
    assert_eq!(updated.sections[0].title, "Checked draft");
    assert_eq!(host.module_settings(ID).unwrap(), form("saved"));
    updated
}

fn request(command: &str, source: CommandSource) -> CommandRequest {
    CommandRequest::new(CommandId::new(command).unwrap(), source, selection())
}

fn commands(host: &ModuleHost, chrome: &ModuleChrome) -> Vec<CommandOutcome> {
    let (send, refresh) = mpsc::channel();
    host.set_view_refresh_sink(Some(Arc::new(Refresh(send))));
    let cancel = CancelToken::new();
    thread::scope(|scope| {
        let watch =
            scope.spawn(|| host.run_command(ID, request("watch", CommandSource::Palette), &cancel));
        refresh.recv_timeout(WAIT).unwrap();
        if host.is_native(ID) {
            assert!(matches!(
                host.set_package_enabled(&chrome.module_id, false),
                Err(AccessError::Busy(_))
            ));
        } else {
            assert!(matches!(
                host.set_module_enabled(ID, false),
                Err(HostError::ModuleBusy { .. })
            ));
        }
        let mut outcomes = Vec::new();
        for source in [
            CommandSource::Palette,
            CommandSource::Menu,
            CommandSource::Shortcut,
            CommandSource::Toolbar,
            CommandSource::StatusBar,
        ] {
            let result = host
                .run_command(ID, request("sync", source), &CancelToken::new())
                .unwrap();
            let message = result.message.as_ref().unwrap();
            assert!(message.starts_with(&format!("{source:?} used ")));
            assert_redacted(message);
            outcomes.push(result);
        }
        cancel.cancel();
        // Check that the module observed cancellation, even if the host returned early.
        refresh.recv_timeout(WAIT).unwrap();
        assert_eq!(
            watch.join().unwrap(),
            Err(HostError::Module(ModuleError::Cancelled))
        );
        outcomes
    })
}

fn exercise(
    remote: bool,
) -> (
    ModuleChrome,
    SettingsSchema,
    Vec<CommandOutcome>,
    ViewDocument,
) {
    let temp = tempfile::tempdir().unwrap();
    let config =
        ModuleHostConfig::new(temp.path()).with_picked_secrets(Arc::new(Window::default()));
    let host = Arc::new(ModuleHost::start(
        config,
        if remote {
            vec![]
        } else {
            vec![Arc::new(Probe)]
        },
    ));
    if remote {
        install(&host, temp.path(), "window-peer", &Probe);
        start_peer(&host);
    }
    let schema = settings(&host);
    let [chrome] = host.chrome().try_into().unwrap();
    assert_eq!(chrome.module_id, ID);
    assert_eq!(chrome.module_name, "Deploys");
    assert_eq!(
        chrome
            .menu_items
            .iter()
            .map(|item| item.menu)
            .collect::<Vec<_>>(),
        ModuleMenu::ALL
    );
    let sync = chrome.command("sync").unwrap();
    assert!(sync.applies(&selection()));
    assert!(!sync.applies(&CommandContext::default()));
    assert_eq!(chrome.toolbar_items[0].commands(), [&sync.id]);
    assert_eq!(chrome.statusbar_items[0].command.as_ref(), Some(&sync.id));

    host.set_picked_secret(&chrome.module_id, PROJECT, "token", Some("project-key"))
        .unwrap();
    let outcomes = commands(&host, &chrome);
    let popover = chrome.statusbar_items[1].view.clone().unwrap();
    let document = host
        .render_view(ID, ViewRequest::new(popover, selection()))
        .unwrap();
    assert!(!document.is_empty());
    assert_redacted(&format!("{document:?}"));

    let saved = host.module_settings(ID).unwrap();
    let switch = |enabled| {
        if remote {
            host.set_package_enabled(&chrome.module_id, enabled)
                .unwrap();
            if enabled {
                start_peer(&host);
            }
        } else {
            host.set_module_enabled(ID, enabled).unwrap();
        }
    };
    let sync = || {
        host.run_command(
            ID,
            request("sync", CommandSource::Palette),
            &CancelToken::new(),
        )
    };
    switch(false);
    assert!(host.chrome().is_empty());
    assert!(host.views().is_empty());
    assert!(matches!(
        host.module_settings_schema(ID),
        Err(HostError::ModuleOff { .. })
    ));
    assert!(matches!(sync(), Err(HostError::ModuleOff { .. })));
    switch(true);
    assert_eq!(host.chrome(), std::slice::from_ref(&chrome));
    assert_eq!(host.views().len(), 1);
    assert_eq!(host.module_settings(ID).unwrap(), saved);
    assert_eq!(
        host.module_settings_schema(ID).unwrap().sections[0].title,
        "Unchecked"
    );
    assert_eq!(sync().unwrap(), outcomes[0]);
    host.set_picked_secret(&chrome.module_id, PROJECT, "token", None)
        .unwrap();
    assert!(matches!(
        sync(),
        Err(HostError::Module(ModuleError::Denied { .. }))
    ));
    host.shutdown();
    (chrome, schema, outcomes, document)
}

pub(super) fn parity() {
    assert_eq!(exercise(true), exercise(false));
}
