//! Resolve operator-selected versions without giving exporters a database,
//! paths, local labels, or the workflow's private input and output maps.
use super::{File, UNAVAILABLE};
use factory_module_api::{
    CancelToken,
    artifact::{Execution, Manifest, Outcome, Role},
};
use factory_modules::{
    ModuleHost,
    artifacts::{Access, Approval, Offer},
};
use uuid::Uuid;

// A syntactically valid custom subtype can still encode a private filename.
// Unknown types remain eligible for their selected kind, with no MIME label.
fn public_format(media: &str) -> Option<String> {
    let media = media.to_ascii_lowercase();
    matches!(
        media.as_str(),
        "application/json"
            | "application/pdf"
            | "application/xml"
            | "application/octet-stream"
            | "application/zip"
            | "application/yaml"
            | "image/png"
            | "image/jpeg"
            | "image/webp"
            | "image/gif"
            | "image/svg+xml"
            | "text/plain"
            | "text/markdown"
            | "text/csv"
            | "text/html"
            | "text/xml"
            | "text/yaml"
    )
    .then_some(media)
}

impl File {
    /// Worker-only. The caller supplies the approved access and keeps the
    /// delivery ID stable for retries. No automatic subscription is created.
    pub(super) fn approve_delivery(
        &self,
        host: &ModuleHost,
        offer: &Offer,
        access: Access,
        delivery_id: Uuid,
    ) -> Result<Approval, &'static str> {
        let selected = &self.record;
        let db = self.db.lock().map_err(|_| UNAVAILABLE)?;
        if !access.inventory
            || !db
                .path()
                .is_some_and(|path| host.uses_artifact_database(path))
        {
            return Err(UNAVAILABLE);
        }
        let version = db
            .artifact_version(selected.project_id, &selected.run_id, &selected.version_id)
            .map_err(|_| UNAVAILABLE)?
            .filter(|v| v.sha256 == selected.sha256 && v.media_type == selected.media_type)
            .ok_or(UNAVAILABLE)?;
        if version.sensitive && access.contents {
            return Err(UNAVAILABLE);
        }
        let mut executions = Vec::new();
        if access.executions {
            let execution = |role, attempt: &str| Execution {
                role,
                run_id: host.telemetry.opaque("run", &version.run_id),
                step_execution_id: host.telemetry.step_execution_id(attempt),
            };
            executions.push(execution(Role::Producer, &version.attempt));
            for attempt in db
                .artifact_attempts(version.project_id, &version.run_id)
                .map_err(|_| UNAVAILABLE)?
            {
                if attempt
                    .scope
                    .inputs
                    .as_ref()
                    .is_some_and(|pins| pins.values().any(|id| id == &version.version_id))
                {
                    let role = if attempt.review.is_some() {
                        Role::Reviewer
                    } else {
                        Role::Consumer
                    };
                    executions.push(execution(role, &attempt.attempt));
                }
            }
        }
        drop(db);
        let manifest = Manifest {
            version_id: version.version_id,
            sha256: version.sha256,
            byte_count: version.byte_count,
            media_type: public_format(&version.media_type).filter(|_| !version.sensitive),
            schema_version: version.schema_version,
            executions,
        };
        host.approve_artifact(offer, access, delivery_id.to_string(), manifest)
            .map_err(|_| "Review the artifact destination and access again.")
    }

    /// Re-read by the approved version and digest, even if a newer version
    /// now exists. Release SQLite before entering any module code.
    pub(super) fn delivery_source(
        &self,
        host: &ModuleHost,
        approval: &Approval,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, Outcome> {
        if cancel.is_cancelled() || !approval.active(host) {
            return Err(Outcome::Cancelled {});
        }
        let approved = &approval.delivery().manifest;
        if approved.version_id != self.version() || approved.sha256 != self.digest() {
            return Err(Outcome::Rejected {});
        }
        let source = || {
            let db = self.db.lock().ok()?;
            if !db
                .path()
                .is_some_and(|path| host.uses_artifact_database(path))
            {
                return None;
            }
            let version = db
                .artifact_version(self.record.project_id, &self.record.run_id, self.version())
                .ok()??;
            if version.sha256 != approved.sha256
                || version.byte_count != approved.byte_count
                || version.media_type != self.record.media_type
                || (version.sensitive && (approval.contents() || approved.media_type.is_some()))
            {
                return None;
            }
            if !approval.contents() {
                return Some(None);
            }
            db.read_artifact(version.project_id, &version.run_id, self.version())
                .ok()
                .map(Some)
        };
        source().ok_or(Outcome::Rejected {})
    }

    #[cfg(test)]
    pub(super) fn deliver(
        &self,
        host: &ModuleHost,
        approval: &Approval,
        cancel: &CancelToken,
    ) -> Outcome {
        self.delivery_source(host, approval, cancel)
            .map(|bytes| host.deliver_artifact(approval, bytes, cancel))
            .unwrap_or_else(|outcome| outcome)
    }
}
