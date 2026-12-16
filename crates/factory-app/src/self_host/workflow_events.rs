//! Dev-only workflow Logs exercise. All charts are embedded. The launcher
//! supplies a case name and a numeric loopback port, never a path or URL.
use super::*;
use factory_module_api::{
    exporter::{Ack, Batch, Destination, Exporter, LogBatch},
    settings::SettingsItem,
};
use factory_modules::telemetry::DIRECT_LOGS;
use factory_types::self_host::{Machine, simulate_machine};
use factory_workflows::chart::Document;
use serde_json::Value;
use std::sync::Mutex;

type Check<T = ()> = Result<T, &'static str>;

const DEVELOPMENT: &str = include_str!("../../../../examples/workflow-events/development.json");
const OVERLAY: &str = include_str!("../../../../examples/workflow-events/collector/overlay.json");
const DOCUMENT: &str = include_str!("../../../../examples/workflow-events/document.yaml");
const EXECUTION: &str = "workflow_id,workflow_version,step_id,step_execution_id,step_attempt,lane_id,gate_id,outcome,failure,provider,reported_model,agent_sha256,duration_ns,environment";
const METADATA: &str = "workflow.id,workflow.source_sha256,workflow.execution_sha256,frozen_execution_sha256,agents.sha256,skills.sha256,models.step_id,models.model,settings.max_parallel_steps,settings.isolated_worktree,modules.id,modules.version,bruk_version,bruk_build,runtime_version,repository.base_commit,repository.dirty";
const SYSTEM: &str = "system.os_name,system.os_version,system.os_build,system.cpu_model,system.physical_cores,system.logical_cores,conditions.installed_bytes,conditions.available_bytes";
const MODULE: &str = "module.fixture.receiver";

pub(super) fn chart(document: bool) -> Check<String> {
    let source = if document { DOCUMENT } else { artifacts::FLOW };
    let mut flow = Document::parse(source)
        .map_err(|_| "fixture source")?
        .authored()
        .clone();
    if document {
        // One ordinary agent reply, then the file-free publishing example.
        flow["initial"] = json!("control");
        flow["states"]["control"] = json!({"invoke":{
            "id":"ordinary","src":"bruk.agent",
            "input":{"agent":"planner","prompt":"PRIVATE-PROMPT-CONTROL Bearer CREDENTIAL_CANARY"},
            "onDone":{"target":"quality"}
        }});
    } else {
        let meta = &mut flow["meta"]["bruk"];
        meta["telemetry"] = serde_json::from_str(DEVELOPMENT).map_err(|_| "declarations")?;
        meta["max_parallel_steps"] = json!(2);
        for (path, bindings) in serde_json::from_str::<serde_json::Map<String, Value>>(OVERLAY)
            .map_err(|_| "bindings")?
        {
            flow.pointer_mut(&path).ok_or("attachment point")?["meta"]["bruk"] = bindings;
        }
        for state in ["draft", "GREEN"] {
            flow["states"][state]["invoke"]["input"]["model"] = json!("gpt-5.5");
        }
    }
    Ok(serde_json::to_string_pretty(&flow).unwrap())
}

// A separately approved, in-memory module. Save what the callbacks actually
// received so the launcher can check the privacy boundary independently.
#[derive(Clone, Default)]
pub(super) struct Recorder(Arc<Mutex<Vec<Value>>>);
impl Module for Recorder {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(
            ModuleId::from_static("fixture.receiver"),
            "Receiver",
            "1.0.0",
        )
        .with_capability(factory_module_api::Capability::network(["127.0.0.1"]))
        .with_exporter(factory_module_api::exporter::Contribution {
            traces: true,
            metrics: true,
            ..factory_module_api::exporter::Contribution::logs()
        })
    }
    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(self.clone()))
    }
}

impl Exporter for Recorder {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Some(Destination {
            endpoint: "http://127.0.0.1:1/record".into(),
            project: "test".into(),
        }))
    }
    fn export(&self, _: &ModuleContext, batch: &Batch, _: &CancelToken) -> Ack {
        self.0.lock().unwrap().push(json!(batch));
        Ack::Delivered {}
    }
    fn export_logs(
        &self,
        _: &ModuleContext,
        batch: &LogBatch,
        _: &CancelToken,
    ) -> Result<Ack, ModuleError> {
        self.0.lock().unwrap().push(json!(batch));
        Ok(Ack::Delivered {})
    }
}

pub(super) struct Probe {
    pub(super) recorder: Recorder,
    mode: String,
}

impl Probe {
    pub(super) fn configure(
        desktop: &Desktop,
        options: &str,
        recorder: Recorder,
        document: bool,
    ) -> Check<Self> {
        let mut args = options.split_whitespace();
        let mode = args.next().ok_or("case")?;
        let port = args
            .next()
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|p| *p > 0)
            .ok_or("port")?;
        if args.next().is_some() || document != (mode == "document") {
            return Err("collector options");
        }
        let all = match mode {
            "large" | "small" => {
                let large = mode == "large";
                simulate_machine(Machine {
                    cpu: if large {
                        "Synthetic large"
                    } else {
                        "Synthetic small"
                    },
                    cores: if large { 10 } else { 8 },
                    installed: if large { 16 << 30 } else { 8 << 30 },
                    available: if large { 9 << 30 } else { 3 << 30 },
                });
                true
            }
            "document" => true,
            "logs" | "off" | "revoke" | "interrupt" | "partial" => false,
            _ => return Err("collector case"),
        };
        let host = desktop.mounted.modules.current().ok_or("host")?;
        host.set_module_enabled("fixture.receiver", true)
            .map_err(|_| "fixture module")?;
        let mut page = host.telemetry_page().map_err(|_| "settings")?;
        let events = if document {
            Document::parse(DOCUMENT)
                .map_err(|_| "document")?
                .authored()["meta"]["bruk"]["telemetry"]
                .to_string()
        } else {
            DEVELOPMENT.into()
        };
        for key in ["enabled", "host.logs"] {
            page.values.insert(key.into(), json!(true));
        }
        for prefix in ["host", "logs", MODULE] {
            let machine = all && prefix != MODULE;
            for (field, value) in [
                ("events", json!(events)),
                ("context", json!(all)),
                (
                    "execution",
                    if machine {
                        json!(format!("{EXECUTION},conditions.available_bytes"))
                    } else {
                        json!(EXECUTION)
                    },
                ),
                (
                    "metadata",
                    if machine {
                        json!(format!("{METADATA},{SYSTEM}"))
                    } else {
                        json!(METADATA)
                    },
                ),
            ] {
                page.values.insert(format!("{prefix}.{field}"), value);
            }
        }
        for signal in ["logs", "traces", "metrics"] {
            page.values.insert(
                format!("{signal}.endpoint"),
                json!(format!("http://127.0.0.1:{port}/v1/{signal}")),
            );
        }
        for key in [
            "host.replies",
            "traces.replies",
            "traces.traces",
            "metrics.metrics",
            "module.fixture.receiver.traces",
            "module.fixture.receiver.metrics",
            "module.fixture.receiver.replies",
        ] {
            page.values.insert(key.into(), json!(all));
        }
        page.refresh_workflow_permissions("logs.endpoint");
        for key in ["logs.logs", "module.fixture.receiver.logs"] {
            page.values
                .insert(key.into(), json!(key == "logs.logs" || all));
            page.refresh_workflow_permissions(key);
        }
        host.save_telemetry(&page, Default::default())
            .map_err(|_| "collector settings")?;
        if host.telemetry.workflow_routes().len() != 1 + usize::from(all) {
            return Err("workflow grants");
        }
        if mode == "off" {
            host.stop_telemetry(false).map_err(|_| "disable delivery")?;
        }
        Ok(Self {
            recorder,
            mode: mode.into(),
        })
    }

    pub(super) fn paused(&self, desktop: &mut Desktop, repo: &Path) -> Check {
        let path = repo.join(".agents/bruk/workflows/artifact-cycle.yaml");
        let original = fs::read_to_string(&path).map_err(|_| "original definition")?;
        fs::write(path, original.replace("Normalize name", "PRIVATE-EDIT"))
            .map_err(|_| "edit after freeze")?;
        self.health(desktop, false)?;
        let host = desktop.mounted.modules.current().ok_or("host")?;
        if self.mode == "revoke" {
            let mut page = host.telemetry_page().map_err(|_| "revoke")?;
            page.values.insert("logs.logs".into(), json!(false));
            page.refresh_workflow_permissions("logs.logs");
            host.save_telemetry(&page, Default::default())
                .map_err(|_| "revoke")?;
            if !host.telemetry.workflow_routes().is_empty() {
                return Err("revocation");
            }
        }
        host.telemetry.shutdown();
        Ok(())
    }

    pub(super) fn finished(&self, desktop: &mut Desktop, db: &ProjectDatabase, run: &str) -> Check {
        self.health(desktop, true)?;
        desktop
            .mounted
            .modules
            .current()
            .ok_or("host")?
            .telemetry
            .shutdown();
        // Verify the note actually reached the private gate answer before
        // relying on its absence from telemetry and signed evidence.
        if self.mode != "document" {
            let journal = db
                .workflow_journal(1, run)
                .map_err(|_| "review journal")?
                .ok_or("review journal")?;
            let history = journal.checkpoint().state().snapshot.history();
            if !history.iter().any(|visit| {
                visit.work.src == "bruk.gate"
                    && json!(visit.result)["Completed"]["note"] == "NOTE_CANARY"
            }) {
                return Err("missing private note control");
            }
        }
        let evidence = db.audit_export(run).map_err(|_| "signed evidence")?;
        let package: Value = serde_json::from_slice(&evidence).map_err(|_| "evidence format")?;
        let count = db.audit_status(run).map_err(|_| "audit count")?.count;
        let signed = package.to_string();
        if count == 0
            || package["records"]
                .as_array()
                .is_none_or(|r| r.len() as u64 != count)
            || [
                "CREDENTIAL_CANARY",
                "delivery.",
                "publishing.",
                "run.metadata",
                "PRIVATE-",
                "ORDINARY_REPLY_CONTROL",
                "NOTE_CANARY",
            ]
            .iter()
            .any(|s| signed.contains(s))
            || db.pending_archive_count(None).map_err(|_| "archive")? != 0
        {
            return Err("evidence or archive isolation");
        }
        Ok(())
    }

    fn health(&self, desktop: &mut Desktop, finished: bool) -> Check {
        let host = desktop.mounted.modules.current().ok_or("host")?;
        let expected = match self.mode.as_str() {
            "off" => "Off",
            "revoke" if finished => "Off",
            "partial" => " rejected",
            "interrupt" if finished => " uncertain",
            _ => "Last success",
        };
        desktop
            .app
            .wait_until("Logs delivery", LIMIT, |_| {
                let status = host.telemetry.health(DIRECT_LOGS);
                match expected {
                    "Off" => status.is_none(),
                    " rejected" => status.is_some_and(|h| h.rejected > 0 && h.retries == 0),
                    " uncertain" => status.is_some_and(|h| h.uncertain > 0 && h.retries > 0),
                    _ => status.is_some_and(|h| h.last_success_ns.is_some()),
                }
            })
            .map_err(|_| expected)?;
        let page = host.telemetry_page().map_err(|_| "read health")?;
        let status = page.schema.items().find_map(|item| match item {
            SettingsItem::InfoRow(row) if row.id == "logs.health" => Some(row.value.as_str()),
            _ => None,
        });
        if !status
            .is_some_and(|message| message.contains(expected) && !message.contains("PRIVATE-"))
        {
            return Err("Logs delivery health");
        }
        Ok(())
    }

    pub(super) fn document(&self, mut desktop: Desktop, db: &ProjectDatabase) -> Check {
        let app = &mut desktop.app;
        for target in [
            "id:sidebar-workflows-1",
            "id:wfo-row-documents",
            "id:wfo-inspector-run",
            "id:wfo-run-start",
        ] {
            app.wait_for_within(target, LIMIT)
                .and_then(|()| app.press(target))
                .map_err(|_| target)?;
        }
        let run = artifacts::saved(&desktop, RunExecutionState::Succeeded)?;
        if !db
            .artifact_versions(1, &run)
            .map_err(|_| "files")?
            .is_empty()
        {
            return Err("unexpected files");
        }
        self.finished(&mut desktop, db, &run)
    }

    pub(super) fn save_recording(&self, root: &Path) -> Check {
        let batches = self.recorder.0.lock().unwrap();
        fs::write(root.join("receiver.json"), json!(&*batches).to_string())
            .map_err(|_| "module recording")
    }
}

#[cfg(test)]
#[test]
fn embedded_collector_charts_compile() {
    for document in [false, true] {
        let source = chart(document).unwrap();
        let doc = Document::parse(&source).unwrap();
        let registry = factory_workflows::registry::Registry::default();
        registry.compile(&doc).unwrap();
        assert!(doc.metadata().telemetry.is_some());
    }
}
