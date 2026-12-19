//! The host owns the form and the saved grants. Neither the settings pane
//! of an exporter nor its executable can approve itself.
use super::*;
use crate::{HostError, ModuleHost, secrets::HostSecretsService};
use factory_module_api::{
    ModuleError, ModuleId,
    secret::SecretString,
    services::{SecretsService, SettingsScope},
    settings::*,
};
use serde_json::{Value, json};

mod workflow;

const DIRECT: [(&str, &str); 2] = [("traces", DIRECT_TRACES), ("metrics", DIRECT_METRICS)];
const HEADERS: [&str; 3] = ["traces", "metrics", "logs"];
fn owner() -> ModuleId {
    ModuleId::from_static("bruk.telemetry")
}
fn invalid(message: &str) -> HostError {
    ModuleError::invalid_input(message).into()
}
fn on(map: &SettingsMap, key: &str) -> bool {
    map.get(key).and_then(Value::as_bool) == Some(true)
}
fn text<'a>(map: &'a SettingsMap, key: &str) -> &'a str {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

#[derive(Clone, Default)]
pub struct SettingsPage {
    pub schema: SettingsSchema,
    pub values: SettingsMap,
    offers: Vec<Offer>,
    profile: String,
    stop_epoch: u64,
    approval_epoch: u64,
    redactors: Option<Arc<ActiveRedactors>>,
    approvals: BTreeMap<String, workflow::Approval>,
    // Only the endpoint and random revision. Never put a header on the form.
    saved_logs_key: Option<(String, String)>,
}

fn choices(section: &mut SettingsSection, values: &mut SettingsMap, prefix: &str, rich: bool) {
    for (key, label) in [
        ("workflows", "Workflow traces and metrics"),
        ("chats", "Chats"),
        ("tools", "Tool activity"),
        ("native", "Verified native spans"),
        ("codex_rollout", "Codex response usage from local rollouts"),
        (
            "transcript",
            "Antigravity response usage from local transcripts",
        ),
        ("prompts", "Prompt text"),
        ("replies", "Reply text"),
        ("tool_inputs", "Tool inputs"),
        ("tool_outputs", "Tool outputs"),
    ] {
        if !rich && !matches!(key, "workflows" | "chats" | "tools" | "native") {
            continue;
        }
        let id = format!("{prefix}.{key}");
        let default = matches!(key, "workflows" | "chats" | "tools");
        section.items.push(
            Field::new(&id, label, FieldKind::Bool)
                .with_default(default)
                .into(),
        );
        values.entry(id).or_insert(json!(default));
    }
}
fn capture(map: &SettingsMap, prefix: &str) -> Capture {
    let enabled = |key: &str| on(map, &format!("{prefix}.{key}"));
    Capture {
        workflows: enabled("workflows"),
        chats: enabled("chats"),
        tools: enabled("tools"),
        native: enabled("native"),
        transcript: enabled("transcript"),
        codex_rollout: enabled("codex_rollout"),
        prompts: enabled("prompts"),
        replies: enabled("replies"),
        tool_inputs: enabled("tool_inputs"),
        tool_outputs: enabled("tool_outputs"),
    }
}
fn grant(map: &SettingsMap, prefix: &str) -> Grant {
    Grant {
        traces: on(map, &format!("{prefix}.traces")),
        metrics: on(map, &format!("{prefix}.metrics")),
        capture: capture(map, prefix),
    }
}
fn status(t: &Telemetry, id: &str) -> String {
    match t.health(id) {
        None => "Off".into(),
        Some(h) => delivery_status(h, t.now_ns()),
    }
}

fn delivery_status(h: Health, now_ns: u64) -> String {
    let mut parts = Vec::new();
    if let Some(error) = h.error {
        parts.push(error.to_owned());
    }
    if let Some(last) = h.last_success_ns {
        let seconds = now_ns.saturating_sub(last) / 1_000_000_000;
        parts.push(match seconds {
            0 => "Last success just now".into(),
            1..60 => format!("Last success {seconds}s ago"),
            60..3600 => format!("Last success {}m ago", seconds / 60),
            3600..86400 => format!("Last success {}h ago", seconds / 3600),
            _ => format!("Last success {}d ago", seconds / 86400),
        });
    } else if h.error.is_none() {
        parts.push("Waiting for data".into());
    }
    parts.push(format!("{} dropped", h.dropped));
    if h.rejected > 0 {
        parts.push(format!("{} rejected", h.rejected));
    }
    if h.uncertain > 0 {
        parts.push(format!("{} uncertain", h.uncertain));
    }
    parts.push(format!("{} retries", h.retries));
    parts.join(" · ")
}

impl ModuleHost {
    // A bare token may be a perfectly valid event name or category even
    // when the complete Authorization value would fail the schema.
    pub(super) fn redact_telemetry_authorization(&self, header: &str) {
        let secrets = &self.shared.redactors.module_values;
        secrets.add("module", &secrecy::SecretString::from(header));
        if let Some((_, token)) = header.trim().split_once(' ') {
            secrets.add("module", &secrecy::SecretString::from(token.trim()));
        }
    }

    fn telemetry_secrets(&self) -> HostSecretsService {
        HostSecretsService::new(
            owner(),
            self.shared.secret_store.clone(),
            &self.shared.secret_namespace,
            self.shared.redactors.clone(),
        )
    }
    fn telemetry_values(&self) -> Result<SettingsMap, HostError> {
        let map = self.shared.settings.load(&owner(), SettingsScope::Global)?;
        Ok(if text(&map, "profile") == self.binding() {
            map
        } else {
            SettingsMap::new()
        })
    }
    // A copied database, failed update or new endpoint must never point to
    // an unrelated header. Only the random revision is stored in SQLite.
    fn account(&self, map: &SettingsMap, signal: &str) -> Option<String> {
        let revision = text(map, &format!("{signal}.key"));
        let endpoint = text(map, &format!("{signal}.endpoint"));
        (!revision.is_empty()).then(|| {
            self.telemetry
                .opaque(signal, &json!([endpoint, revision]).to_string())
        })
    }
    fn binding(&self) -> String {
        self.telemetry
            .opaque("profile", &self.shared.secret_namespace)
    }
    fn offer_binding(&self, offer: &Offer) -> String {
        self.telemetry.opaque(
            &offer.module,
            &json!([offer.destination, offer.signals]).to_string(),
        )
    }
    pub fn telemetry_page(&self) -> Result<SettingsPage, HostError> {
        let (stop_epoch, approval_epoch) = {
            let routes = lock(&self.telemetry.0.routes);
            (routes.stop_epoch, routes.approval_epoch)
        };
        let mut values = self.telemetry_values()?;
        let mut host=SettingsSection::new("capture","OpenTelemetry")
            .with_description("External delivery starts off. Both Bruk and the destination must allow each source. Claude and Codex need a verified local build for request detail. Codex and Antigravity have separate options for local response usage. OpenRouter reports chat usage directly. Organization-managed traffic is separate.")
            .with_item(Field::new("enabled","Allow external delivery",FieldKind::Bool).with_default(false));
        host.items.push(
            InfoRow::new(
                "native.health",
                "Native trace losses",
                format!(
                    "{} dropped batches or spans this session",
                    self.telemetry.native_losses()
                ),
            )
            .into(),
        );
        choices(&mut host, &mut values, "host", true);
        let mut schema = SettingsSchema::new().with_section(host);
        for (signal, id) in DIRECT {
            let mut section=SettingsSection::new(signal,format!("OTLP/HTTP {signal}"))
                .with_description(format!("Use HTTPS or a numeric loopback address ending in /v1/{signal}. Changing the endpoint clears its saved Authorization header."))
                .with_item(Field::new(format!("{signal}.{signal}"),format!("Send {signal}"),FieldKind::Bool).with_default(false))
                .with_item(Field::new(format!("{signal}.endpoint"),"Endpoint",FieldKind::text()))
                .with_item(Field::new(format!("{signal}.environment"),"Environment",FieldKind::text()))
                .with_item(InfoRow::new(format!("{signal}.health"),"Delivery",status(&self.telemetry,id)));
            choices(&mut section, &mut values, signal, signal == "traces");
            if self.account(&values, signal).is_some() {
                section.items.push(
                    Field::new(
                        format!("{signal}.forget"),
                        "Remove saved Authorization header",
                        FieldKind::Bool,
                    )
                    .into(),
                );
            }
            section.items.push(
                SettingAction::new(
                    format!("test-{signal}"),
                    format!("Test {signal} with an empty batch"),
                )
                .into(),
            );
            schema.sections.push(section);
        }
        workflow::sections(
            &mut schema,
            &self.telemetry,
            self.account(&values, "logs").is_some(),
        );
        let mut offers = vec![];
        for entry in self
            .entries()
            .into_iter()
            .filter(|e| e.is_on() && e.manifest.contributions.exporter.is_some())
        {
            let id = entry.manifest.id.as_str();
            let prefix = format!("module.{id}");
            let mut section = SettingsSection::new(&prefix, &entry.manifest.name);
            if let Ok(Some(offer)) = self.exporter_offer(id) {
                let binding = self.offer_binding(&offer);
                if text(&values, &format!("{prefix}.approved")) != binding {
                    values.retain(|key, _| {
                        key.rsplit_once('.').is_none_or(|(name, _)| name != prefix)
                    });
                }
                section.description = Some(format!(
                    "{} · {}",
                    offer.destination.project, offer.destination.endpoint
                ));
                if offer.signals.traces || offer.signals.metrics {
                    section.items.push(
                        InfoRow::new(
                            format!("{prefix}.health"),
                            "Trace and metric delivery",
                            status(&self.telemetry, id),
                        )
                        .into(),
                    );
                }
                for (signal, supported) in [
                    ("traces", offer.signals.traces),
                    ("metrics", offer.signals.metrics),
                ] {
                    if supported {
                        section.items.push(
                            Field::new(
                                format!("{prefix}.{signal}"),
                                format!("Approve {signal}"),
                                FieldKind::Bool,
                            )
                            .with_default(false)
                            .into(),
                        );
                    }
                }
                if offer.signals.traces || offer.signals.metrics {
                    choices(&mut section, &mut values, &prefix, offer.signals.traces);
                }
                workflow::module_controls(&mut section, &offer, &self.telemetry);
                offers.push(offer)
            } else {
                section.items.push(
                    InfoRow::new(
                        format!("{prefix}.missing"),
                        "Off",
                        if entry.manifest.contributions.settings_pane {
                            "Select this module under Telemetry to set up the destination, then refresh OpenTelemetry."
                        } else {
                            "Set up this destination in Settings › Modules."
                        },
                    )
                    .into(),
                );
            }
            schema.sections.push(section)
        }
        let mut page = SettingsPage {
            schema,
            saved_logs_key: values.get("logs.key").and_then(|key| {
                Some((text(&values, "logs.endpoint").into(), key.as_str()?.into()))
            }),
            values,
            offers,
            profile: self.binding(),
            stop_epoch,
            approval_epoch,
            redactors: Some(self.shared.redactors.clone()),
            approvals: BTreeMap::new(),
        };
        page.refresh_workflow_permissions("");
        Ok(page)
    }

    pub fn save_telemetry(
        &self,
        page: &SettingsPage,
        [traces, metrics]: [SecretString; 2],
    ) -> Result<(), HostError> {
        self.save_telemetry_with_logs(page, [traces, metrics, SecretString::new("")])
    }

    pub fn save_telemetry_with_logs(
        &self,
        page: &SettingsPage,
        keys: [SecretString; 3],
    ) -> Result<(), HostError> {
        let _guard = lock(&self.telemetry.0.settings);
        if page.profile != self.binding() {
            return Err(invalid("The active folder changed. Reopen OpenTelemetry."));
        }
        if page.stop_epoch != lock(&self.telemetry.0.routes).stop_epoch {
            return Err(invalid("Delivery was stopped. Reopen OpenTelemetry."));
        }
        let previous = self.telemetry_values()?;
        let mut next = page.schema.resolve(&page.values);
        next.retain(|key, _| page.schema.field(key).is_some());
        if !page.schema.check_values(&next).is_empty() {
            return Err(invalid("Check the OpenTelemetry fields."));
        }
        if page.approval_epoch != lock(&self.telemetry.0.routes).approval_epoch
            && (!page.approvals.is_empty() || previous.keys().any(|k| k.ends_with(".permission")))
        {
            return Err(invalid(
                "Workflow event permissions changed. Reopen OpenTelemetry.",
            ));
        }
        let mut endpoints = std::collections::BTreeSet::new();
        if on(&next, "logs.logs") {
            endpoints.insert(text(&next, "logs.endpoint").to_owned());
        }
        for (signal, _) in DIRECT {
            let endpoint = text(&next, &format!("{signal}.endpoint"));
            let enabled = on(&next, &format!("{signal}.{signal}"));
            let env = text(&next, &format!("{signal}.environment"));
            if (enabled || !endpoint.is_empty()) && !valid_endpoint(endpoint, signal == "traces") {
                return Err(invalid("Check the OTLP address and its signal path."));
            }
            if env.len() > 64
                || !env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            {
                return Err(invalid(
                    "Use a short environment name with letters, digits, dots, underscores or hyphens.",
                ));
            }
            if enabled {
                endpoints.insert(endpoint.to_owned());
            }
        }
        for offer in &page.offers {
            let prefix = format!("module.{}", offer.module);
            let access = grant(&next, &prefix);
            if access.traces || access.metrics || on(&next, &format!("{prefix}.logs")) {
                if (access.traces || access.metrics) && !offer.allows(access)
                    || self.exporter_offer(&offer.module)?.as_ref() != Some(offer)
                {
                    return Err(invalid(
                        "The exporter changed. Refresh its details before approving.",
                    ));
                }
                if !endpoints.insert(offer.destination.endpoint.clone()) {
                    return Err(invalid("This address already receives telemetry."));
                }
                next.insert(
                    format!("{prefix}.approved"),
                    json!(self.offer_binding(offer)),
                );
            }
        }
        next.insert("profile".into(), json!(self.binding()));
        for (signal, key) in HEADERS.into_iter().zip(&keys) {
            let field = format!("{signal}.endpoint");
            let saved = format!("{signal}.key");
            let forget = next.remove(&format!("{signal}.forget")) == Some(json!(true));
            if !key.is_empty() {
                if key.expose().contains(char::is_control)
                    || key.expose().len() > 4096
                    || text(&next, &field).is_empty()
                {
                    return Err(invalid("Check the Authorization header and endpoint."));
                }
                self.redact_telemetry_authorization(key.expose());
                if signal == "logs" && on(&next, "logs.logs") {
                    return Err(invalid(
                        "Save the new Logs header with workflow approval off, then review and approve the recipient.",
                    ));
                }
                next.insert(saved, json!(Uuid::new_v4().simple().to_string()));
            } else if !forget
                && text(&next, &field) == text(&previous, &field)
                && let Some(revision) = previous.get(&saved)
            {
                next.insert(saved, revision.clone());
            }
        }
        page.save_workflow_permissions(&mut next, &self.shared.redactors)?;
        let secrets = self.telemetry_secrets();
        let mut created = Vec::new();
        let save = || -> Result<(), HostError> {
            for (signal, key) in HEADERS.into_iter().zip(keys) {
                if !key.is_empty()
                    && let Some(id) = self.account(&next, signal)
                {
                    secrets.set(&id, "OpenTelemetry Authorization", &key)?;
                    created.push(id);
                }
            }
            self.shared
                .settings
                .save(&owner(), SettingsScope::Global, &next)?;
            Ok(())
        };
        if let Err(error) = save() {
            for id in created {
                let _ = secrets.delete(&id);
            }
            return Err(error);
        }
        // A concurrent Stop can clear the routes while the save writes
        // secrets. Never reopen the gate for a superseded save.
        let mut retired = vec![];
        let current = {
            let mut routes = lock(&self.telemetry.0.routes);
            if page.stop_epoch == routes.stop_epoch {
                routes.approval_epoch += 1;
                routes.stopped = !on(&next, "enabled");
                // Close changed grants before Keychain or a live module
                // lookup can block installation of the new routes.
                retired.extend(routes.workflows.extract_if(.., |id, route| {
                    let key = if id == DIRECT_LOGS {
                        "logs.permission".into()
                    } else {
                        format!("module.{id}.permission")
                    };
                    let changed = !on(&next, "enabled") || previous.get(&key) != next.get(&key);
                    if changed {
                        route.revoke();
                    }
                    changed
                }));
                true
            } else {
                false
            }
        };
        drop(retired);
        let applied = if current {
            self.apply_delivery(&next, &previous)
        } else {
            Err(invalid("Delivery was stopped. Reopen OpenTelemetry."))
        };
        for signal in HEADERS {
            if let Some(old) = self.account(&previous, signal)
                && self.account(&next, signal).as_ref() != Some(&old)
            {
                secrets.delete(&old)?;
            }
        }
        applied
    }

    fn apply_delivery(&self, map: &SettingsMap, previous: &SettingsMap) -> Result<(), HostError> {
        self.telemetry.set_capture(capture(map, "host"));
        if !on(map, "enabled") || text(map, "profile") != self.binding() {
            self.telemetry.stop_delivery();
            return Ok(());
        }
        let epoch = lock(&self.telemetry.0.routes).approval_epoch;
        let mut failed = false;
        for (signal, id) in DIRECT {
            let access = grant(map, signal);
            if !access.traces && !access.metrics {
                self.telemetry.remove(id);
                continue;
            }
            let env = format!("{signal}.environment");
            let field = format!("{signal}.endpoint");
            if self.telemetry.health(id).is_some()
                && text(map, &env) == text(previous, &env)
                && text(map, &field) == text(previous, &field)
                && self.account(map, signal) == self.account(previous, signal)
                && access == grant(previous, signal)
            {
                continue;
            }
            self.telemetry.remove(id);
            let account = self.account(map, signal);
            let key = if let Some(id) = account.as_deref() {
                match self.telemetry_secrets().get(id) {
                    Ok(Some(v)) => Some(v),
                    _ => {
                        failed = true;
                        continue;
                    }
                }
            } else {
                None
            };
            failed |= self
                .direct_otlp_with_revision(
                    text(map, &format!("{signal}.endpoint")),
                    text(map, &env),
                    access,
                    key,
                    account.as_deref(),
                )
                .is_err();
        }
        failed |= self.apply_workflow_permission(map, None, epoch).is_err();
        for entry in self
            .entries()
            .into_iter()
            .filter(|e| e.manifest.contributions.exporter.is_some())
        {
            let id = entry.manifest.id.as_str();
            let prefix = format!("module.{id}");
            let approval = format!("{prefix}.approved");
            if grant(map, &prefix) != grant(previous, &prefix)
                || text(map, &approval) != text(previous, &approval)
            {
                let retired = lock(&self.telemetry.0.routes).sinks.remove(id);
                drop(retired);
            }
            if self.telemetry.health(id).is_none()
                || on(map, &format!("{prefix}.logs"))
                    && self.telemetry.workflow_health(id).is_none()
            {
                let epoch = lock(&self.telemetry.0.routes).approval_epoch;
                failed |= self.activate_exporter(id, map, epoch).is_err();
            }
        }
        if failed {
            return Err(invalid(
                "One or more destinations could not start. Check access and credentials.",
            ));
        }
        Ok(())
    }
    fn activate_exporter(
        &self,
        id: &str,
        map: &SettingsMap,
        approval_epoch: u64,
    ) -> Result<(), HostError> {
        let prefix = format!("module.{id}");
        let access = grant(map, &prefix);
        if on(map, "enabled")
            && text(map, "profile") == self.binding()
            && (access.traces || access.metrics || on(map, &format!("{prefix}.logs")))
            && let Some(offer) = self.exporter_offer(id)?
            && self.offer_binding(&offer) == text(map, &format!("{prefix}.approved"))
        {
            let logs = self.apply_workflow_permission(map, Some(&offer), approval_epoch);
            if (access.traces || access.metrics) && self.telemetry.health(id).is_none() {
                self.approve_exporter_at(&offer, access, approval_epoch)?;
            }
            logs?;
        }
        Ok(())
    }
    pub(crate) fn restore_telemetry(&self) {
        if let Ok(map) = self.telemetry_values()
            && !map.is_empty()
        {
            let _ = self.apply_delivery(&map, &SettingsMap::new());
        }
    }
    // A future install of the same ID and endpoint may be a different
    // executable. Never revive a grant after package trust was withdrawn.
    pub(crate) fn forget_exporter_grant(
        &self,
        id: &ModuleId,
    ) -> Result<(), factory_module_api::services::StorageError> {
        let _guard = lock(&self.telemetry.0.settings);
        let mut values = self.shared.settings.load(&owner(), SettingsScope::Global)?;
        let prefix = format!("module.{id}");
        if values.remove(&format!("{prefix}.approved")).is_some() {
            values.remove(&format!("{prefix}.traces"));
            values.remove(&format!("{prefix}.metrics"));
            values.remove(&format!("{prefix}.logs"));
            values.remove(&format!("{prefix}.permission"));
            self.shared
                .settings
                .save(&owner(), SettingsScope::Global, &values)?;
        }
        // Invalidate open permission forms and outstanding exporter
        // lookups even if the next installation offers the same URL.
        lock(&self.telemetry.0.routes).approval_epoch += 1;
        Ok(())
    }
    pub(crate) fn restore_exporter(&self, id: &str) {
        // Reading a module's destination may block. Carry the epoch through
        // that call instead of holding either host lock across activation.
        let epoch = {
            let routes = lock(&self.telemetry.0.routes);
            if routes.closed || routes.stopped {
                return;
            }
            routes.approval_epoch
        };
        if let Ok(map) = self.telemetry_values() {
            let _ = self.activate_exporter(id, &map, epoch);
        }
    }
    pub fn stop_telemetry(&self, reset: bool) -> Result<(), HostError> {
        self.telemetry.stop_delivery();
        let _guard = lock(&self.telemetry.0.settings);
        self.telemetry.stop_delivery();
        let previous = self.telemetry_values()?;
        let mut map = if reset {
            SettingsMap::new()
        } else {
            previous.clone()
        };
        map.insert("enabled".into(), json!(false));
        self.shared
            .settings
            .save(&owner(), SettingsScope::Global, &map)?;
        if reset {
            self.telemetry.set_capture(Capture::default());
            for signal in HEADERS {
                if let Some(account) = self.account(&previous, signal) {
                    self.telemetry_secrets().delete(&account)?;
                }
            }
        }
        Ok(())
    }
    pub fn test_otlp(
        &self,
        page: &SettingsPage,
        signal: &str,
        key: SecretString,
    ) -> Result<(), HostError> {
        let field = format!("{signal}.endpoint");
        let endpoint = text(&page.values, &field);
        if page.profile != self.binding()
            || page.stop_epoch != lock(&self.telemetry.0.routes).stop_epoch
            || key.expose().contains(char::is_control)
            || key.expose().len() > 4096
            || !match signal {
                "metrics" | "traces" => valid_endpoint(endpoint, signal == "traces"),
                "logs" => endpoint_host(endpoint).is_some() && endpoint.ends_with("/v1/logs"),
                _ => false,
            }
        {
            return Err(invalid("Check the endpoint and signal path."));
        }
        let previous = self.telemetry_values()?;
        let authorization = if !key.is_empty() {
            Some(key)
        } else if let Some(account) = self.account(&previous, signal)
            && endpoint == text(&previous, &field)
            && !on(&page.values, &format!("{signal}.forget"))
        {
            Some(
                self.telemetry_secrets()
                    .get(&account)?
                    .ok_or_else(|| invalid("Re-enter the Authorization header."))?,
            )
        } else {
            None
        };
        if let Some(value) = &authorization {
            self.redact_telemetry_authorization(value.expose());
        }
        if signal == "logs" && self.shared.redactors.matches_bytes(endpoint.as_bytes()) {
            return Err(invalid("Remove private values from the Logs endpoint."));
        }
        let result = delivery::post_json(
            self.shared.transport.as_ref(),
            endpoint,
            authorization.as_ref(),
            b"{}",
            signal == "logs",
        );
        match result {
            Ok(reply) if (200..=299).contains(&reply.status) => {
                if signal != "logs" || workflow_logs::accepted_probe(reply) {
                    Ok(())
                } else {
                    Err(invalid(
                        "The receiver did not confirm the empty Logs batch. Check the endpoint.",
                    ))
                }
            }
            Ok(reply) if matches!(reply.status, 401 | 403) => {
                Err(invalid("The receiver denied access. Check credentials."))
            }
            Ok(_) => Err(invalid(
                "The receiver rejected the empty batch. Check the endpoint.",
            )),
            Err(_) => Err(invalid(
                "Cannot reach the receiver. Check the address and network.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySettings, ModuleHostConfig, testing::OtlpReceiver};
    use factory_secrets::MemoryStore;

    fn headers(auth: &str) -> [SecretString; 2] {
        [SecretString::new(auth), SecretString::new("")]
    }

    #[test]
    fn delivery_age_remains_visible_after_a_later_failure() {
        let last = 5_000_000_000;
        let health = Health {
            last_success_ns: Some(last),
            error: Some("Access denied. Check credentials and project."),
            dropped: 17,
            retries: 3,
            ..Health::default()
        };
        assert_eq!(
            delivery_status(health, last + 125_000_000_000),
            "Access denied. Check credentials and project. · Last success 2m ago · 17 dropped · 3 retries"
        );
        let delivered = Health {
            error: None,
            ..health
        };
        assert!(delivery_status(delivered, last - 1).starts_with("Last success just now"));
        for (s, age) in [(59, "59s"), (60, "1m"), (3600, "1h"), (86400, "1d")] {
            assert!(
                delivery_status(delivered, last + s * 1_000_000_000)
                    .starts_with(&format!("Last success {age} ago"))
            );
        }
        let failed = Health {
            last_success_ns: None,
            ..health
        };
        assert!(!delivery_status(failed, last).contains("success"));
        assert!(delivery_status(Health::default(), last).starts_with("Waiting for data"));
    }

    #[test]
    fn held_run_cannot_follow_a_rotated_authorization_to_a_different_tenant() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(MemorySettings::new());
        let secrets = Arc::new(MemoryStore::new());
        let open = || {
            ModuleHost::start(
                ModuleHostConfig::new(dir.path())
                    .with_settings(settings.clone())
                    .with_secret_store(secrets.clone(), "profile"),
                vec![],
            )
        };
        let host = open();
        let mut page = host.telemetry_page().unwrap();
        page.values.insert("enabled".into(), json!(true));
        for (signal, _) in DIRECT {
            page.values
                .insert(format!("{signal}.{signal}"), json!(true));
            page.values.insert(
                format!("{signal}.endpoint"),
                json!(format!("https://collector.invalid/v1/{signal}")),
            );
        }
        host.save_telemetry(&page, headers("Bearer tenant-one"))
            .unwrap();
        let saved = host.telemetry.route_ids();
        assert_eq!(saved.len(), 2);
        host.shutdown();
        let host = open();
        assert_eq!(host.telemetry.route_ids(), saved);
        let can_resume = |ids: &[String]| {
            // The runner restores the original grants from the checkpoint.
            let mut run = host.telemetry.start(Operation::Run);
            run.restrict_routes(ids.to_vec());
            let traces = run.context().captures(|_| true);
            run.suspend();
            traces
        };
        assert!(can_resume(&saved));
        let page = host.telemetry_page().unwrap();
        host.save_telemetry(&page, headers("Bearer tenant-two"))
            .unwrap();
        let rotated = host.telemetry.route_ids();
        assert_eq!(rotated.len(), 2);
        // Only the trace header changed. Metrics retain their identity.
        assert_eq!(rotated.iter().filter(|id| saved.contains(id)).count(), 1);
        assert!(!can_resume(&saved));
        assert!(can_resume(&rotated));

        let mut page = host.telemetry_page().unwrap();
        page.values.insert("traces.forget".into(), json!(true));
        host.save_telemetry(&page, headers("")).unwrap();
        assert!(!can_resume(&rotated));
        assert!(can_resume(&host.telemetry.route_ids()));
    }

    #[test]
    fn routes_survive_restart_but_never_move_headers_between_endpoints_or_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Arc::new(MemorySettings::new());
        let secrets = Arc::new(MemoryStore::new());
        let receiver = OtlpReceiver::default();
        let request = || {
            receiver
                .requests
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
        };
        let base = "https://collector.invalid";
        let open = |profile: &str| {
            ModuleHost::start(
                receiver
                    .attach(ModuleHostConfig::new(dir.path()))
                    .with_settings(settings.clone())
                    .with_secret_store(secrets.clone(), profile),
                vec![],
            )
        };
        let host = open("a");
        assert!(host.telemetry.route_ids().is_empty());
        let mut page = host.telemetry_page().unwrap();
        let mut set = |k: &str, v: Value| {
            page.values.insert(k.into(), v);
        };
        set("enabled", json!(true));
        set("traces.traces", json!(true));
        set("traces.endpoint", json!(format!("{base}/v1/metrics")));
        assert!(host.save_telemetry(&page, headers("canary")).is_err());
        page.values
            .insert("traces.endpoint".into(), json!(format!("{base}/v1/traces")));
        host.save_telemetry(&page, headers("Bearer canary"))
            .unwrap();
        assert_eq!(host.telemetry.route_ids().len(), 1);
        let page = host.telemetry_page().unwrap();
        assert!(!format!("{:?}", page.values).contains("canary"));
        host.test_otlp(&page, "traces", SecretString::new(""))
            .unwrap();
        let probe = request();
        assert_eq!(probe.url, OtlpReceiver::TRACES);
        assert_eq!(probe.headers["authorization"], "Bearer canary");
        assert_eq!(probe.body, json!({}));
        host.telemetry.stop_delivery();
        let other = open("b");
        assert!(other.telemetry.route_ids().is_empty());
        assert!(other.save_telemetry(&page, headers("")).is_err());

        let host = open("a");
        assert_eq!(host.telemetry.route_ids().len(), 1);
        let mut page = host.telemetry_page().unwrap();
        page.values.insert("metrics.metrics".into(), json!(true));
        page.values.insert(
            "metrics.endpoint".into(),
            json!(format!("{base}/v1/metrics")),
        );
        host.save_telemetry(&page, headers("")).unwrap();
        assert_eq!(host.telemetry.route_ids().len(), 2);
        let span = host.telemetry.start(Operation::Run);
        let id = span.context().context.trace_id.clone();
        span.finish(Outcome::Success);
        // Workers can send the two signals in either order and split the metrics across posts.
        let check_run = |mut expected_trace: Option<&str>| {
            let mut completed = false;
            while !completed || expected_trace.is_some() {
                let post = request();
                if post.body.get("resourceSpans").is_some() {
                    assert_eq!(post.url, OtlpReceiver::TRACES);
                    assert_eq!(post.headers["authorization"], "Bearer canary");
                    let spans = &post.body["resourceSpans"][0]["scopeSpans"][0]["spans"];
                    assert_eq!(spans.as_array().unwrap().len(), 1);
                    assert_eq!(spans[0]["traceId"], expected_trace.take().unwrap());
                } else {
                    assert_eq!(post.url, format!("{base}/v1/metrics"));
                    assert!(!post.headers.contains_key("authorization"));
                    let metrics = &post.body["resourceMetrics"][0]["scopeMetrics"][0]["metrics"];
                    for metric in metrics.as_array().unwrap() {
                        if metric["name"] == "bruk.operation.completed" {
                            assert!(!completed);
                            let points = metric["sum"]["dataPoints"].as_array().unwrap();
                            assert_eq!(points.len(), 1);
                            assert_eq!(points[0]["asDouble"], 1.0);
                            completed = true;
                        }
                    }
                }
            }
        };
        check_run(Some(&id));
        page.values.insert(
            "traces.endpoint".into(),
            json!(format!("{base}/new/v1/traces")),
        );
        host.save_telemetry(&page, headers("")).unwrap();
        host.test_otlp(&page, "traces", SecretString::new(""))
            .unwrap();
        let probe = request();
        assert_eq!(probe.url, format!("{base}/new/v1/traces"));
        assert!(!probe.headers.contains_key("authorization"));
        page.values.insert("traces.traces".into(), json!(false));
        host.save_telemetry(&page, headers("")).unwrap();
        assert_eq!(host.telemetry.route_ids().len(), 1);
        host.telemetry
            .start(Operation::Run)
            .finish(Outcome::Success);
        check_run(None);
        host.stop_telemetry(false).unwrap();
        assert!(host.telemetry.route_ids().is_empty());
        assert!(open("a").telemetry.route_ids().is_empty());
        assert!(
            receiver.requests.try_recv().is_err(),
            "unexpected HTTP request"
        );
    }
}
