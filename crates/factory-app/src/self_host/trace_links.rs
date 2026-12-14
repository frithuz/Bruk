//! Exercise the real module's project settings and viewer links in the
//! headless desktop. Acknowledgements stay local. No key or network access.
use super::*;
use factory_config::ProjectSandboxMode;
use factory_module_api::{
    ModuleSettingsHandler,
    exporter::{Ack, Batch, Destination, Exporter, Link},
};
use factory_modules::{
    ModuleHost,
    telemetry::{Grant, Operation, Outcome},
};

pub(super) const ID: &str = "bruk.langfuse";
const CHAT: &str = "trace-fixture";
const BUTTON: &str = "id:telemetry-open-bruk.langfuse";
type Check = Result<(), &'static str>;

struct Local(Arc<dyn Module>);
impl Module for Local {
    fn manifest(&self) -> ModuleManifest {
        self.0.manifest()
    }
    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        self.0.settings_handler()
    }
    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Self(self.0.clone())))
    }
}

impl Exporter for Local {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        self.0.exporter().unwrap().destination(ctx)
    }
    fn export(&self, _: &ModuleContext, _: &Batch, _: &CancelToken) -> Ack {
        Ack::Delivered {}
    }
    fn link(&self, ctx: &ModuleContext, target: &Link) -> Option<String> {
        self.0.exporter()?.link(ctx, target)
    }
}

pub(super) fn fixture() -> Arc<dyn Module> {
    let exporter = factory_modules::offline_builtin_modules()
        .into_iter()
        .find(|m| m.manifest().id.as_str() == ID)
        .expect("missing shipped exporter");
    Arc::new(Local(exporter))
}

pub(super) fn save_chat(db: &ProjectDatabase, project: u64) -> Check {
    let mut chat = factory_chat::ChatSession::new(
        CHAT,
        project,
        "fixture",
        AgentProviderId::from_static("fixture"),
        None,
        None,
        ProjectSandboxMode::WorkspaceWrite,
        factory_types::current_unix_seconds(),
    );
    chat.title = "Viewer fixture".into();
    db.save_chat_session(&chat).map_err(|_| "chat fixture")
}

pub(super) fn enable(host: &ModuleHost) -> Check {
    host.set_module_enabled(ID, true)
        .map_err(|_| "enable viewer")?;
    let settings = serde_json::from_value(json!({
        "region": "custom",
        "origin": "https://viewer.invalid/team",
        "project": "offline",
        "api_key": "offline-reference",
    }))
    .map_err(|_| "fixture values")?;
    host.save_module_settings(ID, &settings)
        .map_err(|_| "viewer settings")?;
    let offer = host
        .exporter_offer(ID)
        .ok()
        .flatten()
        .ok_or("viewer offer")?;
    host.approve_exporter(
        &offer,
        Grant {
            traces: true,
            ..Default::default()
        },
    )
    .map_err(|_| "viewer approval")?;
    let mut turn = host.telemetry.start(Operation::Chat);
    turn.fields().session_id = Some(host.telemetry.opaque("chat", CHAT));
    turn.finish(Outcome::Success);
    Ok(())
}

fn press(app: &mut Headless, id: &'static str) -> Check {
    app.wait_for_within(id, LIMIT)
        .and_then(|()| app.press(id))
        .map_err(|_| id)
}

fn check(app: &mut Headless, path: &str) -> Check {
    let expected = format!("https://viewer.invalid/team/project/offline/{path}");
    press(app, BUTTON)?;
    app.wait_until("opened the selected trace", LIMIT, |screen| {
        screen.opened_urls().last() == Some(&expected)
    })
    .map_err(|_| "wrong trace target")
}

pub(super) fn verify(app: &mut Headless, host: &ModuleHost, db: &ProjectDatabase) -> Check {
    let runs = db
        .list_all_workflow_runs()
        .map_err(|_| "read trace fixture run")?;
    let id = &runs.first().ok_or("trace run missing")?.id;
    app.wait_until("delivery acknowledged", LIMIT, |_| {
        host.telemetry
            .viewers(id, false)
            .iter()
            .any(|v| v.available())
    })
    .map_err(|_| "trace receipt")?;
    press(app, "id:sidebar-workflows-1")?;
    press(app, "id:wfo-row-self-host")?;
    press(app, "id:wfo-recent-run-1")?;
    check(app, &format!("traces/{}", host.telemetry.opaque("run", id)))?;
    press(app, "id:sidebar-chats-1")?;
    press(app, "id:chat-row-trace-fixture")?;
    check(
        app,
        &format!("sessions/{}", host.telemetry.opaque("chat", CHAT)),
    )?;
    host.set_module_enabled(ID, false)
        .map_err(|_| "disable viewer")?;
    press(app, "id:sidebar-workflows-1")?;
    press(app, "id:wfo-row-self-host")?;
    press(app, "id:wfo-recent-run-1")?;
    app.wait_for_gone(BUTTON, LIMIT)
        .map_err(|_| "disabled trace action")
}
