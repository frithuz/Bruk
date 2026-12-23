//! Dev-only, synthetic archive exercise. All paths and workflow inputs are
//! fixed. The launcher supplies only loopback ports and a disposable S3 key.
use super::*;
use artifacts::press;
use factory_module_api::artifact::Manifest;
use factory_modules::{ModuleHost, artifacts::Scope, telemetry::Grant};
use factory_storage::{ArtifactProgress as Progress, ArtifactTransfer, ArtifactVersion};
use std::{io::Read, net::TcpStream};
use trace_links::ID as LANGFUSE;

type Check<T = ()> = Result<T, &'static str>;
const SDK: &str = "acme.archive";
const MANIFEST: &str = include_str!("../../../../examples/native-module/archive/module.json");

pub(super) struct Probe {
    pub(super) events: Option<workflow_events::Probe>,
    recorder: workflow_events::Recorder,
    mode: String,
    service: u16,
    barrier: u16,
    key: String,
}

impl Probe {
    pub(super) fn configure(
        desktop: &mut Desktop,
        db: &ProjectDatabase,
        options: &str,
        recorder: workflow_events::Recorder,
        root: &Path,
    ) -> Check<Self> {
        let mut args = options.split_whitespace();
        let mode = args.next().ok_or("archive case")?;
        let mut port = || {
            args.next()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p > 0)
                .ok_or("archive port")
        };
        let peer = port()?;
        let http = port()?;
        let service = port()?;
        let barrier = port()?;
        let otel = port()?;
        let key = args
            .next()
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("test key")?;
        let host = desktop.mounted.modules.current().ok_or("host")?;
        if args.next().is_some()
            || !host.telemetry.route_ids().is_empty()
            || host.module_info(LANGFUSE).is_none_or(|m| m.enabled)
        {
            return Err("unexpected initial services");
        }
        telemetry::install_bridge(&host, root, peer, "archive", MANIFEST)?;
        set_port(&host, http)?;
        let events = match mode {
            "logs" | "capture" => {
                let case = if mode == "logs" { "logs" } else { "large" };
                Some(workflow_events::Probe::configure(
                    desktop,
                    &format!("{case} {otel}"),
                    recorder.clone(),
                    false,
                )?)
            }
            "traces" => {
                configure_langfuse(&host, &mut desktop.app, db, service, key, Some(otel))?;
                let offer = host
                    .exporter_offer(LANGFUSE)
                    .ok()
                    .flatten()
                    .ok_or("trace offer")?;
                host.approve_exporter(
                    &offer,
                    Grant {
                        traces: true,
                        ..Default::default()
                    },
                )
                .map_err(|_| "trace approval")?;
                None
            }
            "files" | "inventory" | "off" | "both" | "disable" | "failure" | "cancel"
            | "restart" | "change" | "revoke" => None,
            _ => return Err("archive case"),
        };
        if host.telemetry.capture().replies != (mode == "capture") {
            return Err("trace reply capture");
        }
        Ok(Self {
            events,
            recorder,
            mode: mode.to_owned(),
            service,
            barrier,
            key: key.to_owned(),
        })
    }

    pub(super) fn restart(&self, launch: &Launch) -> Check<Desktop> {
        let agents = artifacts::Agents::for_collector(self.recorder.clone(), false);
        let desktop = mount(launch, Offline::Artifacts(agents), false, true)?;
        let host = desktop.mounted.modules.current().ok_or("host")?;
        telemetry::register_bridge(&host)?;
        if !host.artifact_exporter_ready(SDK) || host.modules().len() != desktop.modules.len() + 1 {
            return Err("archive registration after restart");
        }
        Ok(desktop)
    }

    pub(super) fn publish(&self, desktop: &mut Desktop, db: &ProjectDatabase, run: &str) -> Check {
        let host = desktop.mounted.modules.current().ok_or("host")?;
        let app = &mut desktop.app;
        if !db
            .audit_delivery_status(run)
            .map_err(|_| "audit status")?
            .ends_with("No records queued for delivery.")
            || !db
                .artifact_transfers(1)
                .map_err(|_| "archive status")?
                .is_empty()
        {
            return Err("unrequested delivery");
        }
        let mode = self.mode.as_str();
        if matches!(mode, "off" | "traces") {
            return Ok(());
        }
        let versions = db.artifact_versions(1, run).map_err(|_| "versions")?;
        let [plan, report] = selected(&versions)?;
        approve(&host, SDK, !matches!(mode, "inventory" | "capture"))?;
        if matches!(mode, "both" | "capture" | "disable") {
            configure_langfuse(&host, app, db, self.service, &self.key, None)?;
            approve(&host, LANGFUSE, true)?;
            open(app, LANGFUSE)?;
            send(app, &versions, plan)?;
            if mode == "disable" {
                self.wait_for_request()?;
                host.set_module_enabled(LANGFUSE, false)
                    .map_err(|_| "disable Langfuse")?;
            }
            close(app)?;
        }
        open(app, SDK)?;
        if matches!(
            mode,
            "inventory" | "capture" | "files" | "logs" | "failure" | "restart" | "cancel"
        ) {
            send(app, &versions, plan)?;
            wait_for_sdk(db, &plan.version_id, Progress::Confirmed)?;
        }
        send(app, &versions, report)?;
        if matches!(mode, "cancel" | "restart" | "change" | "revoke") {
            self.wait_for_request()?;
            match mode {
                "restart" => {
                    host.stop_artifact_delivery();
                    return close(app);
                }
                "cancel" => {
                    press(app, "id:prefs-archive-refresh")?;
                    press(app, "id:prefs-archive-0-cancel")?;
                }
                _ => {
                    // The report is in flight. Leave another approved version
                    // in the queue so dispatch must recheck this grant.
                    send(app, &versions, plan)?;
                    if mode == "change" {
                        set_port(&host, self.service)?;
                    } else {
                        press(app, "id:prefs-module-acme-archive-artifact-revoke")?;
                    }
                    wait_for_sdk(db, &plan.version_id, Progress::Cancelled)?;
                }
            }
            wait_for_sdk(db, &report.version_id, Progress::Unknown)?;
        } else {
            let status = if mode == "failure" {
                Progress::Partial
            } else {
                Progress::Confirmed
            };
            wait_for_sdk(db, &report.version_id, status)?;
        }
        close(app)
    }

    // Synchronize with the receiver holding an HTTP acknowledgement. Never
    // assume that crossing the durable "sending" boundary means bytes arrived.
    fn wait_for_request(&self) -> Check {
        let mut stream = TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.barrier))
            .map_err(|_| "receiver barrier")?;
        let mut signal = [0];
        stream
            .set_read_timeout(Some(LIMIT))
            .and_then(|_| stream.read_exact(&mut signal))
            .map_err(|_| "request not received")?;
        (signal == [1]).then_some(()).ok_or("receiver refused")
    }

    pub(super) fn recover(&self, desktop: &mut Desktop, db: &ProjectDatabase) -> Check {
        let app = &mut desktop.app;
        if self.mode == "failure" {
            open(app, SDK)?;
            press(app, "id:prefs-archive-0-review")?;
            press(app, "id:prefs-archive-0-repeat")?;
            let report = db
                .artifact_transfers(1)
                .map_err(|_| "partial")?
                .pop()
                .ok_or("report")?;
            wait_for_sdk(db, &report.version, Progress::Confirmed)?;
            close(app)?;
        }
        trace_links::until("pending archive", || {
            db.pending_archive_count(None).ok() == Some(0)
        })?;
        let host = desktop.mounted.modules.current().ok_or("host")?;
        let mut deliveries = Vec::new();
        for item in db.artifact_transfers(1).map_err(|_| "deliveries")? {
            let received = match &item.receipt_key {
                Some(key) => host
                    .confirmed_artifact_delivery(key)
                    .map_err(|_| "receipt")?,
                None => None,
            };
            let expected = item.recipient.contents && item.progress == Progress::Confirmed;
            if received.as_ref() != expected.then_some(&item.id) {
                return Err("receipt did not match delivery");
            }
            if expected {
                restore(&host, db, &item)?;
            }
            deliveries.push(json!({
                "version":item.version, "sha256":item.sha256, "delivery":item.id,
                "module":item.recipient.module, "contents":item.recipient.contents,
                "progress":format!("{:?}",item.progress), "attempts":item.attempts
            }));
        }
        let root = db.profile().ok_or("profile")?.home().root();
        fs::write(root.join("deliveries.json"), json!(deliveries).to_string())
            .map_err(|_| "delivery summary")
    }
}

// Only the originating handler can validate its opaque receipt. Restore it
// under the original, still-live permission after the profile reopens.
fn restore(host: &ModuleHost, db: &ProjectDatabase, item: &ArtifactTransfer) -> Check {
    let grant = host
        .artifact_grant(1, &item.recipient.module)
        .ok_or("missing grant")?;
    let offer = host
        .granted_artifact_offer(&grant)
        .map_err(|_| "renewed access")?;
    let version = db
        .artifact_version(1, &item.run, &item.version)
        .ok()
        .flatten()
        .ok_or("receipt version")?;
    let manifest = Manifest {
        version_id: version.version_id,
        byte_count: version.byte_count,
        sha256: version.sha256,
        executions: Vec::new(),
        media_type: None,
        schema_version: None,
    };
    let approval = host
        .approve_artifact(&offer, grant.scope().access(), item.id.clone(), manifest)
        .map_err(|_| "receipt approval")?;
    let _active = host
        .bind_artifact_approval(&grant, &approval)
        .map_err(|_| "receipt scope")?;
    if !host
        .restore_artifact_receipt(&approval)
        .map_err(|_| "receipt restore")?
    {
        return Err("no receipt");
    }
    Ok(())
}

fn set_port(host: &ModuleHost, port: u16) -> Check {
    host.save_module_settings(
        SDK,
        &[("port".into(), json!(port.to_string()))]
            .into_iter()
            .collect(),
    )
    .map_err(|_| "archive settings")
}

fn configure_langfuse(
    host: &ModuleHost,
    app: &mut Headless,
    db: &ProjectDatabase,
    port: u16,
    key: &str,
    trace: Option<u16>,
) -> Check {
    let pair = format!("testarchive:{key}");
    let bucket = trace_links::credential(app, db, "Test bucket", &pair)?;
    let viewer = trace
        .map(|_| trace_links::credential(app, db, "Test traces", "TRACE_CANARY"))
        .transpose()?;
    app.press_key("mod+,").map_err(|_| "settings")?;
    press(app, "id:prefs-tab-modules")?;
    press(app, "id:prefs-module-row-bruk-langfuse")?;
    press(app, "id:prefs-module-bruk-langfuse-switch")?;
    // Exercise Bruk's real module fields and credential pickers. Saving a
    // reference in a settings map alone must never give access to a key.
    let mut save = |field: &'static str, value: &str| -> Check {
        let target = format!("id:prefs-module-bruk-langfuse-setting-{field}");
        app.wait_for_within(&target, LIMIT).map_err(|_| field)?;
        match field {
            "s3_credential" | "api_key" | "region" => {
                app.press(&target).map_err(|_| field)?;
                let option = format!("{target}-option-{value}");
                app.wait_for_within(&option, LIMIT)
                    .and_then(|()| app.press(&option))
                    .map_err(|_| field)?;
            }
            _ => {
                app.type_text(&target, value).map_err(|_| field)?;
                app.press(&format!("{target}-save")).map_err(|_| field)?;
            }
        }
        trace_links::until(field, || {
            host.module_settings(LANGFUSE)
                .is_ok_and(|settings| settings.get(field).is_some_and(|v| v == value))
        })
    };
    save("s3_endpoint", &format!("http://127.0.0.1:{port}"))?;
    save("s3_bucket", "test-archive")?;
    save("s3_prefix", "approved")?;
    save("s3_credential", &bucket)?;
    if let Some((otel, reference)) = trace.zip(viewer) {
        save("region", "custom")?;
        save("origin", &format!("http://127.0.0.1:{otel}"))?;
        save("project", "example")?;
        save("api_key", &reference)?;
    } else {
        press(app, "id:prefs-module-bruk-langfuse-setting-s3_enabled")?;
        trace_links::until("enable S3", || {
            host.module_settings(LANGFUSE)
                .is_ok_and(|settings| settings.get("s3_enabled") == Some(&json!(true)))
        })?;
    }
    close(app)?;
    let publish = trace.is_none();
    let s3 = host.artifact_offer(LANGFUSE).map_err(|_| "publishing")?;
    let traces = host.exporter_offer(LANGFUSE).map_err(|_| "tracing")?;
    if s3.is_some() != publish || traces.is_some() != trace.is_some() {
        return Err("trace and bucket settings crossed");
    }
    Ok(())
}

fn approve(host: &ModuleHost, module: &str, contents: bool) -> Check {
    let review = host
        .review_artifacts(1, module)
        .map_err(|_| "access review")?;
    let scope = Scope {
        json: true,
        contents,
        ..Default::default()
    };
    host.set_artifact_access(&review, Some(scope))
        .map_err(|_| "access approval")
}

fn open(app: &mut Headless, module: &str) -> Check {
    app.press_key("mod+,").map_err(|_| "settings")?;
    press(app, "id:prefs-tab-modules")?;
    // The Artifact access card appears before the async settings pane
    // finishes loading. Its project buttons are disabled during that load.
    if module == LANGFUSE {
        press(app, "id:prefs-module-row-bruk-langfuse")?;
        app.wait_for_within("id:prefs-module-bruk-langfuse-setting-s3_endpoint", LIMIT)
            .map_err(|_| "bucket settings pane")?;
        press(app, "id:prefs-module-bruk-langfuse-artifact-project-1")?;
        press(app, "id:prefs-module-bruk-langfuse-artifact-history")
    } else {
        press(app, "id:prefs-module-row-acme-archive")?;
        app.wait_for_within("id:prefs-module-acme-archive-setting-port", LIMIT)
            .map_err(|_| "HTTP settings pane")?;
        press(app, "id:prefs-module-acme-archive-artifact-project-1")?;
        press(app, "id:prefs-module-acme-archive-artifact-history")
    }
}

fn close(app: &mut Headless) -> Check {
    app.press_window_close("preferences")
        .map_err(|_| "close settings")
}

fn selected(versions: &[ArtifactVersion]) -> Check<[&ArtifactVersion; 2]> {
    let latest = |name: &str| {
        versions
            .iter()
            .rev()
            .find(|v| v.name == name)
            .ok_or("approved version")
    };
    Ok([latest("plan")?, latest("report")?])
}

fn send(app: &mut Headless, versions: &[ArtifactVersion], file: &ArtifactVersion) -> Check {
    let index = versions
        .iter()
        .filter(|f| f.media_type == "application/json")
        .position(|v| v.version_id == file.version_id)
        .ok_or("version selection")?;
    let target = format!("id:artifact-send-{index}");
    app.wait_for_within(&target, LIMIT)
        .and_then(|_| app.press(&target))
        .map_err(|_| "send version")?;
    app.wait_for_within("Delivery queued.", LIMIT)
        .map_err(|_| "version not queued")
}

fn wait_for_sdk(db: &ProjectDatabase, version: &str, state: Progress) -> Check {
    trace_links::until("archive delivery state", || {
        db.artifact_transfers(1).is_ok_and(|items| {
            items.iter().any(|item| {
                item.recipient.module == SDK && item.version == version && item.progress == state
            })
        })
    })
}

pub(super) fn offline(app: &mut Headless, root: &Path, versions: &[ArtifactVersion]) -> Check {
    press(app, "id:wf-artifact-export")?;
    for file in selected(versions)? {
        let index = versions
            .iter()
            .position(|v| v.version_id == file.version_id)
            .ok_or("version")?;
        let target = format!("id:artifact-select-{index}");
        app.wait_for_within(&target, LIMIT)
            .and_then(|_| app.press(&target))
            .map_err(|_| "offline selection")?;
    }
    press(app, "id:artifact-export-contents")?;
    press(app, "id:artifact-export-preview")?;
    app.on_open_dialog(vec![root.to_owned()])
        .map_err(|_| "offline folder")?;
    press(app, "id:artifact-export-save")?;
    app.wait_for_within("text:/Saved bruk-artifacts-/", LIMIT)
        .map_err(|_| "offline export")?;
    press(app, "id:artifact-export-cancel")
}
