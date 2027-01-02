//! Exercise the real module's project settings and viewer links in the
//! headless desktop. Trace link checks acknowledge offline. The separate
//! route fixture uses only a synthetic credential and loopback receiver.
use super::*;
use factory_config::ProjectSandboxMode;
use factory_module_api::{
    Capability, ModuleSettingsHandler,
    exporter::{Ack, Batch, Destination, Exporter, Link},
};
use factory_modules::{
    ModuleHost,
    telemetry::{Grant, Operation, Outcome},
};

pub(super) const ID: &str = "bruk.langfuse";
const CHAT: &str = "trace-fixture";
const BUTTON: &str = "id:telemetry-open-bruk.langfuse";
/// The action on a run, in the run view's sidebar.
const RUN_BUTTON: &str = "id:wf-inspector-panel >> id:telemetry-open-bruk.langfuse";
type Check = Result<(), &'static str>;

struct Local(Arc<dyn Module>);
impl Module for Local {
    fn manifest(&self) -> ModuleManifest {
        // This offline fixture only acknowledges traces. It does not install
        // the shipped S3 publisher, so it cannot advertise artifact exports.
        let mut manifest = self.0.manifest();
        manifest.contributions.artifact_exporter = None;
        manifest
            .capabilities
            .retain(|capability| !matches!(capability, Capability::ArtifactExport));
        manifest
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
    Arc::new(Local(shipped()))
}

pub(super) fn shipped() -> Arc<dyn Module> {
    factory_modules::offline_builtin_modules()
        .into_iter()
        .find(|m| m.manifest().id.as_str() == ID)
        .expect("missing shipped exporter")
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
    press(app, "id:rp-technical")?;
    app.wait_for_within(RUN_BUTTON, LIMIT)
        .map_err(|_| "trace action in the run's sidebar")?;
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
    app.wait_for_within("id:wf-run-details", LIMIT)
        .map_err(|_| "technical details after disabling viewer")?;
    app.wait_for_gone(BUTTON, LIMIT)
        .map_err(|_| "disabled trace action")
}

/// Use the normal credential picker binding. Only the launcher knows the
/// disposable server's actual secret. The sandboxed app only sees a canary.
pub(super) fn routes(
    app: &mut Headless,
    host: &Arc<ModuleHost>,
    db: &ProjectDatabase,
    options: &str,
) -> Check {
    let port = options
        .split_whitespace()
        .nth(1)
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|p| *p != 0)
        .ok_or("viewer port")?;
    let reference = credential(app, db, "Trace fixture", "VIEWER_CANARY")?;
    host.set_module_enabled(ID, true)
        .map_err(|_| "enable viewer")?;
    let settings = serde_json::from_value(json!({
        "region": "custom",
        "origin": format!("http://127.0.0.1:{port}"),
        "project": "bruk554",
        "api_key": reference,
    }))
    .map_err(|_| "viewer values")?;
    host.save_module_settings(ID, &settings)
        .map_err(|_| "save viewer")?;
    host.set_picked_secret(
        &ModuleId::from_static(ID),
        factory_module_api::services::SettingsScope::Global,
        "settings/api_key",
        Some(&reference),
    )
    .map_err(|_| "bind fixture secret")?;
    host.invoke_module_setting_action(ID, "test", &settings)
        .map_err(|_| "connection test")?;
    subscribe(host)
}

fn subscribe(host: &ModuleHost) -> Check {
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
    .map_err(|_| "approve viewer")?;
    if host.telemetry.route_ids().len() != 4 {
        return Err("expected four routes");
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "Poll loopback delivery under a bounded deadline without advancing the UI clock."
)]
pub(super) fn until(message: &'static str, ready: impl Fn() -> bool) -> Check {
    let start = std::time::Instant::now();
    while !ready() {
        if start.elapsed() > LIMIT {
            return Err(message);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

pub(super) fn after(host: &Arc<ModuleHost>) -> Check {
    let t = &host.telemetry;
    until("chat receipt", || {
        t.viewers("probe", true).iter().any(|v| v.available())
    })?;
    let link = t.viewers("probe", true).remove(0);
    if !host.viewer_url(&link).is_some_and(|s| {
        s.ends_with(&format!(
            "/project/bruk554/sessions/{}",
            t.opaque("chat", "probe")
        ))
    }) {
        return Err("wrong delivered session");
    }
    scenario(host)?;
    // The test receiver answers this operation with HTTP 429. Cancel the
    // exporter while retrying. Keep the same run open on the other routes.
    let interrupted = t.resume(
        factory_module_api::telemetry::SpanContext {
            trace_id: t.opaque("run", "interrupted"),
            span_id: t.opaque("root", "interrupted")[..16].into(),
        },
        Operation::Run,
        t.now_ns(),
    );
    interrupted
        .child(Operation::Preflight)
        .finish(Outcome::Success);
    until("before interruption", || {
        t.viewers("interrupted", false)
            .iter()
            .any(|v| v.available())
    })?;
    interrupted
        .child(Operation::MachineWait)
        .finish(Outcome::Held);
    until("viewer retry", || {
        t.health(ID).is_some_and(|h| h.retries > 0)
    })?;
    t.remove(ID);
    host.set_module_enabled(ID, false).map_err(|_| "revoke")?;
    if t.health(ID).is_some() || host.viewer_url(&link).is_some() || t.route_ids().len() != 3 {
        return Err("viewer still active");
    }
    interrupted
        .child(Operation::Resume)
        .finish(Outcome::Success);
    host.set_module_enabled(ID, true).map_err(|_| "re-enable")?;
    let mut settings = host.module_settings(ID).map_err(|_| "read viewer")?;
    settings.insert("project".into(), json!("second"));
    host.save_module_settings(ID, &settings)
        .map_err(|_| "change project")?;
    subscribe(host)?;
    subscribe(host)?;
    if t.viewers("probe", true).iter().any(|v| v.available()) {
        return Err("stale link");
    }
    interrupted.finish(Outcome::Success);
    t.start(Operation::Recovery).finish(Outcome::Success);
    until("new destination", || {
        t.health(ID).is_some_and(|h| h.last_success_ns.is_some())
    })?;
    host.set_module_enabled(ID, false).map_err(|_| "disable")?;
    t.start(Operation::Cleanup).finish(Outcome::Success);
    Ok(())
}

fn scenario(host: &ModuleHost) -> Check {
    use factory_module_api::{
        agent::{UsageReport, UsageScope},
        telemetry::{Role, Source, SpanContext},
    };
    let t = &host.telemetry;
    let id = t.opaque("run", "viewer");
    let context = SpanContext {
        trace_id: id.clone(),
        span_id: t.opaque("root", "viewer")[..16].into(),
    };
    let start = t.now_ns();
    let mut run = t.resume(context.clone(), Operation::Run, start);
    run.fields().run_id = Some(id.clone());
    let routes = t.route_ids();
    let mut step = run.child(Operation::Step);
    step.fields().attempt = Some(1);
    step.finish(Outcome::Failure);
    run.child(Operation::Workflow).finish(Outcome::Held);
    run.suspend();
    until("held receipt", || {
        t.viewers("viewer", false).iter().any(|v| v.available())
    })?;
    let mut run = t.resume(context, Operation::Run, start);
    run.restrict_routes(routes);
    run.fields().run_id = Some(id);
    run.child(Operation::Resume).finish(Outcome::Success);
    let mut step = run.child(Operation::Step);
    step.fields().attempt = Some(2);
    let mut lead = step.child(Operation::Turn);
    lead.fields().provider = Some("antigravity".into());
    lead.fields().source = Some(Source::Acp);
    lead.fields().usage = Some(
        UsageReport::new(UsageScope::Turn)
            .with_input_tokens(300)
            .with_output_tokens(52),
    );
    let delegation = lead.child(Operation::Delegation);
    let mut child = delegation.child(Operation::Turn);
    child.fields().role = Some(Role::Child);
    child.fields().provider = Some("codex".into());
    child.fields().source = Some(Source::Acp);
    child.fields().usage = Some(
        UsageReport::new(UsageScope::Turn)
            .with_input_tokens(100)
            .with_output_tokens(20),
    );
    child.child(Operation::Tool).finish(Outcome::Success);
    child.finish(Outcome::Success);
    delegation.finish(Outcome::Success);
    lead.finish(Outcome::Success);
    let mut model = step.child(Operation::ModelRequest);
    model.fields().provider = Some("bruk.openrouter".into());
    model.fields().reported_model = Some("gpt-5.5".into());
    model.fields().source = Some(Source::Module);
    model.fields().usage = Some(
        UsageReport::new(UsageScope::Turn)
            .with_input_tokens(100)
            .with_output_tokens(20)
            .with_cost_micros(12345),
    );
    model.child(Operation::HttpAttempt).finish(Outcome::Retry);
    model.child(Operation::HttpAttempt).finish(Outcome::Success);
    model.finish(Outcome::Success);
    step.finish(Outcome::Success);
    run.finish(Outcome::Success);
    Ok(())
}

pub(super) fn credential(
    app: &mut Headless,
    db: &ProjectDatabase,
    name: &str,
    value: &str,
) -> Result<String, &'static str> {
    app.press_key("mod+,").map_err(|_| "settings")?;
    press(app, "id:prefs-tab-secrets")?;
    press(app, "id:prefs-secrets-add-credential-btn")?;
    press(app, "id:prefs-secrets-credential-kind-api_key")?;
    app.type_text("id:prefs-secrets-credential-name-input", name)
        .map_err(|_| "credential name")?;
    app.paste(
        "id:prefs-secrets-credential-value-input",
        &nsh_core::PasteEvent::new(value),
    )
    .map_err(|_| "credential value")?;
    press(app, "id:prefs-secrets-credential-save")?;
    app.wait_for_within(&format!("Saved API key '{name}' in Keychain."), LIMIT)
        .map_err(|_| "credential save")?;
    app.press_window_close("preferences")
        .map_err(|_| "close secrets")?;
    let reference = db
        .list_secrets()
        .map_err(|_| "secret lookup")?
        .into_iter()
        .find(|s| s.name == name)
        .ok_or("missing fixture credential")?
        .id;

    Ok(reference)
}
