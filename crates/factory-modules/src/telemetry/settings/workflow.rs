//! Approval belongs to the profile, the exact recipient and the intersection
//! shown in the form. A persisted revision distinguishes revoke/reapprove
//! from continuing an unchanged grant after restart.
use super::*;
use crate::telemetry::workflow_logs::{Route, Scope};
use serde::{Deserialize, Serialize};

use DIRECT_LOGS as LOGS;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    binding: String,
    revision: Uuid,
}

fn controls(section: &mut SettingsSection, prefix: &str) {
    let field = |key: &str, label: &str, description: &str| {
        Field::new(
            format!("{prefix}.{key}"),
            label,
            FieldKind::Text {
                multiline: true,
                placeholder: None,
            },
        )
        .with_description(description)
    };
    section.items.extend([
        field("events", "Event names, fields and shared IDs", "Paste a workflow event declaration as JSON, or a list of declarations. Remove fields, categories and public IDs to withhold them. Leave blank for no authored events.").into(),
        field("execution", "Execution fields", "Enter exact names separated by commas, such as step_id, step_execution_id, duration_ns, outcome, reported_model.").into(),
        field("metadata", "run.metadata fields", "Enter exact paths such as workflow.id, workflow.source_sha256, models.model, settings.step_timeout_seconds, system.cpu_model, conditions.available_bytes. Blank keeps this event off.").into(),
        Field::new(format!("{prefix}.context"), "Include trace and span IDs", FieldKind::Bool).with_default(false).into(),
    ]);
    if prefix != "host" {
        section.items.extend([
            InfoRow::new(format!("{prefix}.preview"), "Workflow event preview", "").into(),
            Field::new(format!("{prefix}.logs"), "Approve these workflow events", FieldKind::Bool)
                .with_description("Review the recipient and fields above before approving. Changes to access clear this approval.")
                .with_default(false).into(),
        ]);
    }
}

pub(super) fn sections(schema: &mut SettingsSchema, t: &Telemetry, saved_key: bool) {
    let mut host = SettingsSection::new("workflow-capture", "Workflow event capture")
        .with_description("Set the maximum access for workflow events. Trace, metric, file and audit permissions are separate. Only the fields also approved for a destination can leave Bruk.")
        .with_item(Field::new("host.logs", "Allow workflow events", FieldKind::Bool).with_default(false));
    controls(&mut host, "host");
    let mut direct = SettingsSection::new("logs", "OTLP/HTTP workflow events")
        .with_description("Use HTTPS or a numeric loopback address ending in /v1/logs. Approving an event never includes prompts, replies or file contents.")
        .with_item(Field::new("logs.endpoint", "Endpoint", FieldKind::text()))
        .with_item(InfoRow::new("logs.health", "Workflow event delivery", status(t, LOGS)));
    if saved_key {
        direct.items.push(
            Field::new(
                "logs.forget",
                "Remove saved Authorization header",
                FieldKind::Bool,
            )
            .into(),
        );
    }
    direct
        .items
        .push(SettingAction::new("test-logs", "Test logs with an empty batch").into());
    controls(&mut direct, "logs");
    schema.sections.extend([host, direct]);
}

pub(super) fn module_controls(section: &mut SettingsSection, offer: &Offer, t: &Telemetry) {
    if supports_logs(offer) {
        let health = t
            .workflow_health(&offer.module)
            .map_or_else(|| "Off".into(), |h| delivery_status(h, t.now_ns()));
        section.items.push(
            InfoRow::new(
                format!("module.{}.logs_health", offer.module),
                "Workflow event delivery",
                health,
            )
            .into(),
        );
        controls(section, &format!("module.{}", offer.module));
    }
}

// Version 1 contributions never accept Logs, even with a matching destination.
fn supports_logs(offer: &Offer) -> bool {
    offer.signals.supports_logs()
}

fn scope(map: &SettingsMap, prefix: &str) -> Option<Scope> {
    Scope::parse(
        text(map, &format!("{prefix}.events")),
        text(map, &format!("{prefix}.execution")),
        text(map, &format!("{prefix}.metadata")),
        on(map, &format!("{prefix}.context")),
    )
}

// A preview covers only the intersection. Check local drafts too, including
// when a later credential makes a once-public value private.
fn private_field(key: &str, value: &Value, redactors: &ActiveRedactors) -> bool {
    (key == "logs.endpoint" || key.ends_with(".events"))
        && value
            .as_str()
            .is_some_and(|s| redactors.matches_bytes(s.as_bytes()))
}

struct Preview {
    binding: String,
    description: String,
    scope: Scope,
}

fn preview(
    map: &SettingsMap,
    profile: &str,
    offer: Option<&Offer>,
    redactors: &ActiveRedactors,
) -> Result<Preview, &'static str> {
    let (prefix, destination, recipient) = match offer {
        Some(o) if supports_logs(o) => (
            format!("module.{}", o.module),
            format!(
                "{} · {} · {}",
                o.module, o.destination.project, o.destination.endpoint
            ),
            json!([o.module, o.destination, o.signals]),
        ),
        Some(_) => return Err("This exporter does not accept workflow events."),
        None => {
            let endpoint = text(map, "logs.endpoint");
            if endpoint_host(endpoint).is_none() || !endpoint.ends_with("/v1/logs") {
                return Err("Enter a valid OTLP endpoint ending in /v1/logs.");
            }
            (
                "logs".into(),
                endpoint.into(),
                json!([endpoint, text(map, "logs.key")]),
            )
        }
    };
    if !on(map, "host.logs") {
        return Err("Workflow event capture is off.");
    }
    let scope = scope(map, &prefix)
        .zip(scope(map, "host"))
        .map(|(access, host)| access.intersect(&host))
        .ok_or("Check the event declarations and field names.")?;
    let fields = scope
        .preview()
        .ok_or("No event names or metadata fields allowed by both selections.")?;
    let description = format!("{destination}\n{fields}");
    if redactors.matches_bytes(description.as_bytes()) {
        return Err("Remove private values from the destination or workflow event selection.");
    }
    let binding = format!(
        "{:x}",
        Sha256::digest(json!([profile, recipient, scope]).to_string())
    );
    Ok(Preview {
        binding,
        description,
        scope,
    })
}

impl SettingsPage {
    /// Recompute both the visible preview and its consent after every edit.
    /// Only a direct edit to the approval switch can issue a new grant.
    pub fn refresh_workflow_permissions(&mut self, changed: &str) {
        let Some(redactors) = self.redactors.as_ref() else {
            return;
        };
        if matches!(changed, "logs.key" | "logs.forget") {
            self.values.insert("logs.logs".into(), json!(false));
        }
        // Preview the exact recipient that Apply would save. Editing an
        // address never transfers the previous recipient's credential.
        if matches!(changed, "logs.endpoint" | "logs.forget")
            && let Some((endpoint, revision)) = &self.saved_logs_key
        {
            if text(&self.values, "logs.endpoint") == endpoint && !on(&self.values, "logs.forget") {
                self.values.insert("logs.key".into(), json!(revision));
            } else {
                self.values.remove("logs.key");
            }
        }
        if changed.is_empty() {
            // Never echo a known credential in an editable field. Removing
            // it also lets Apply revoke an old grant without retyping it.
            self.values.retain(|k, v| !private_field(k, v, redactors));
        }
        for offer in
            std::iter::once(None).chain(self.offers.iter().filter(|o| supports_logs(o)).map(Some))
        {
            let prefix = offer.map_or_else(|| "logs".into(), |o| format!("module.{}", o.module));
            let toggle = format!("{prefix}.logs");
            let id = format!("{prefix}.preview");
            let result = preview(&self.values, &self.profile, offer, redactors);
            if let Some(SettingsItem::InfoRow(row)) = self
                .schema
                .sections
                .iter_mut()
                .flat_map(|s| &mut s.items)
                .find(|item| item.id() == id)
            {
                row.value = match &result {
                    Ok(p) => p.description.clone(),
                    Err(message) => message.to_string(),
                };
            }
            if on(&self.values, &toggle)
                && let Ok(p) = result
            {
                if changed == toggle {
                    self.approvals.insert(
                        prefix.clone(),
                        Approval {
                            binding: p.binding.clone(),
                            revision: Uuid::new_v4(),
                        },
                    );
                } else if changed.is_empty()
                    && let Some(approval) = approval(&self.values, &prefix)
                {
                    self.approvals.insert(prefix.clone(), approval);
                }
                if self
                    .approvals
                    .get(&prefix)
                    .is_some_and(|a| a.binding == p.binding)
                {
                    continue;
                }
            }
            self.approvals.remove(&prefix);
            self.values.insert(toggle, json!(false));
        }
    }

    pub(super) fn save_workflow_permissions(
        &self,
        map: &mut SettingsMap,
        redactors: &ActiveRedactors,
    ) -> Result<(), HostError> {
        let endpoint = text(map, "logs.endpoint");
        if map.iter().any(|(k, v)| private_field(k, v, redactors)) {
            return Err(invalid(
                "Remove private values from workflow event declarations and destinations.",
            ));
        }
        if !endpoint.is_empty()
            && (endpoint_host(endpoint).is_none() || !endpoint.ends_with("/v1/logs"))
        {
            return Err(invalid(
                "Check the OTLP workflow event endpoint and signal path.",
            ));
        }
        if scope(map, "host").is_none() {
            return Err(invalid(
                "Check the workflow capture declarations and field names.",
            ));
        }
        for offer in
            std::iter::once(None).chain(self.offers.iter().filter(|o| supports_logs(o)).map(Some))
        {
            let prefix = offer.map_or_else(|| "logs".into(), |o| format!("module.{}", o.module));
            if scope(map, &prefix).is_none() {
                return Err(invalid(
                    "Check the workflow event declarations and field names.",
                ));
            }
            if on(map, &format!("{prefix}.logs")) {
                let p = preview(map, &self.profile, offer, redactors).map_err(invalid)?;
                let grant = self
                    .approvals
                    .get(&prefix)
                    .filter(|a| a.binding == p.binding)
                    .ok_or_else(|| {
                        invalid(
                            "Review and approve the workflow event destination and fields again.",
                        )
                    })?;
                map.insert(format!("{prefix}.permission"), json!(grant));
            }
        }
        Ok(())
    }
}

fn approval(map: &SettingsMap, prefix: &str) -> Option<Approval> {
    serde_json::from_value(map.get(&format!("{prefix}.permission"))?.clone()).ok()
}

impl ModuleHost {
    pub(super) fn apply_workflow_permission(
        &self,
        map: &SettingsMap,
        offer: Option<&Offer>,
        epoch: u64,
    ) -> Result<(), HostError> {
        let (id, prefix) = offer.map_or_else(
            || (LOGS, "logs".to_owned()),
            |o| (o.module.as_str(), format!("module.{}", o.module)),
        );
        let approved = || {
            if !on(map, "enabled")
                || !on(map, &format!("{prefix}.logs"))
                || text(map, "profile") != self.binding()
            {
                return None;
            }
            let grant = approval(map, &prefix)?;
            let p = preview(map, &self.binding(), offer, &self.shared.redactors).ok()?;
            if p.binding != grant.binding {
                return None;
            }
            let fingerprint = self
                .telemetry
                .opaque("workflow.logs", &json!(grant).to_string());
            Some((fingerprint, p.scope))
        };
        // Resolve credentials outside the routing lock and register both
        // the full header and its bare token before revalidating the grant.
        let mut authorization = None;
        if offer.is_none()
            && on(map, "logs.logs")
            && let Some(account) = self.account(map, "logs")
        {
            let value = self
                .telemetry_secrets()
                .get(&account)?
                .filter(|v| !v.is_empty() && !v.expose().contains(char::is_control))
                .ok_or_else(|| invalid("Re-enter the Logs Authorization header."))?;
            self.redact_telemetry_authorization(value.expose());
            authorization = Some(value);
        }
        let Some((fingerprint, scope)) = approved() else {
            let mut routes = lock(&self.telemetry.0.routes);
            if epoch == routes.approval_epoch {
                let retired = routes.workflows.remove(id);
                drop(routes);
                drop(retired);
            }
            return Ok(());
        };
        {
            let routes = lock(&self.telemetry.0.routes);
            if routes.closed
                || routes.stopped
                || epoch != routes.approval_epoch
                || routes
                    .workflows
                    .get(id)
                    .is_some_and(|r| r.fingerprint == fingerprint)
            {
                return Ok(());
            }
        }
        let destination = offer.map_or_else(
            || factory_module_api::exporter::Destination {
                endpoint: text(map, "logs.endpoint").into(),
                project: String::new(),
            },
            |offer| offer.destination.clone(),
        );
        let mut route = Route::new(&self.telemetry, fingerprint, scope);
        route.start(self, destination, authorization, offer)?;
        let mut routes = lock(&self.telemetry.0.routes);
        if !routes.closed && !routes.stopped && epoch == routes.approval_epoch {
            let retired = routes.workflows.insert(id.into(), route);
            drop(routes);
            drop(retired);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
