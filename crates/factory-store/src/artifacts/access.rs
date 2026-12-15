//! The settings page and fresh capture notifications share one admission
//! path. The workflow can supply neither a grant nor a historical version.
use super::{Database, File, UNAVAILABLE, spawn_blocking_task};
use crate::host::{is_current_host, module_host_slot};
use factory_module_api::{CancelRegistration, CancelToken, artifact::Outcome};
use factory_modules::artifacts::Approval;
pub use factory_modules::artifacts::Scope;
use factory_modules::{
    HostState, ModuleHost, ModuleHostSlot,
    artifacts::{Grant, Review},
};
use factory_storage::{
    ArtifactProgress as Progress, ArtifactRecipient, ArtifactTransfer, StorageError,
};
use std::sync::{Arc, Weak, mpsc};
use uuid::Uuid;

mod links;
mod queue;
pub mod status;
pub(crate) use queue::watch;

const CHANGED: &str = "Access or destination changed. Review this project again.";

struct Candidate {
    grant: Grant,
    run: String,
    version: String,
}

/// A job has passed the grant and destination checks. Keep the same grant
/// revision and immutable version through dispatch.
struct Job {
    grant: Grant,
    file: File,
}

impl Candidate {
    fn admit(self, db: Database, host: &ModuleHost, automatic: bool) -> Result<Job, &'static str> {
        let record = {
            let db = db.lock().map_err(|_| UNAVAILABLE)?;
            if !db
                .path()
                .is_some_and(|path| host.uses_artifact_database(path))
            {
                return Err(CHANGED);
            }
            db.artifact_version(self.grant.project(), &self.run, &self.version)
                .map_err(|_| UNAVAILABLE)?
                .ok_or(UNAVAILABLE)?
        };
        let scope = self.grant.scope();
        if scope.contents && record.expired_at.is_some() {
            return Err(UNAVAILABLE);
        }
        if (automatic && !scope.automatic)
            || !scope.includes(&record.media_type)
            || (scope.contents && record.sensitive)
        {
            return Err(CHANGED);
        }
        host.granted_artifact_offer(&self.grant)
            .map_err(|_| CHANGED)?;
        Ok(Job {
            grant: self.grant,
            file: File {
                db,
                record,
                previous: None,
            },
        })
    }
}

impl Job {
    fn enqueue(&self) -> Result<&'static str, &'static str> {
        let db = self.file.db.lock().map_err(|_| UNAVAILABLE)?;
        match db.queue_artifact(self.file.version(), &queue::recipient(&self.grant), false) {
            Ok(Progress::Confirmed) => Ok("Delivery already confirmed."),
            Ok(Progress::Queued | Progress::Sending) => Ok("Delivery queued."),
            Ok(Progress::Unknown | Progress::Partial) => {
                Err("Check the destination. Some or all of this version may already have arrived.")
            }
            Ok(_) => Err("This delivery stopped. Check access and the original file."),
            Err(StorageError::Artifact(message)) => Err(message),
            Err(_) => Err(UNAVAILABLE),
        }
    }

    fn authorize(
        &self,
        host: &ModuleHost,
        cancel: &CancelToken,
        id: Uuid,
    ) -> Result<(Approval, CancelRegistration), Progress> {
        let scope = self.grant.scope();
        if cancel.is_cancelled()
            || self.file.record.project_id != self.grant.project()
            || !scope.includes(&self.file.record.media_type)
        {
            return Err(Progress::Cancelled);
        }
        let offer = host
            .granted_artifact_offer(&self.grant)
            .map_err(|_| Progress::Cancelled)?;
        let approval = self
            .file
            .approve_delivery(host, &offer, scope.access(), id)
            .map_err(|_| Progress::Rejected)?;
        let revoke = host
            .bind_artifact_approval(&self.grant, &approval)
            .map_err(|_| Progress::Cancelled)?;
        Ok((approval, revoke))
    }

    fn dispatch(
        &self,
        host: &ModuleHost,
        item: &mut ArtifactTransfer,
        cancel: &CancelToken,
    ) -> Result<Progress, StorageError> {
        if self.file.digest() != item.sha256 {
            return Ok(Progress::Unavailable);
        }
        let Ok(id) = Uuid::parse_str(&item.id) else {
            return Ok(Progress::Rejected);
        };
        let (approval, _revoke) = match self.authorize(host, cancel, id) {
            Ok(authorized) => authorized,
            Err(progress) => return Ok(progress),
        };
        let key = approval.receipt_key();
        if approval.contents() {
            match host.confirmed_artifact_delivery(&key) {
                Ok(Some(_)) => {
                    // Preserve the exact recipient even when a receipt lets
                    // us skip the write boundary after a grant change.
                    item.receipt_key = Some(key);
                    item.recipient.destination = Some(approval.delivery().destination.id.clone());
                    return Ok(Progress::Confirmed);
                }
                Ok(None) => (),
                Err(_) => return Ok(Progress::Unknown),
            }
        }
        let bytes = match self.file.delivery_source(host, &approval, cancel) {
            Ok(bytes) => bytes,
            Err(Outcome::Cancelled {}) => return Ok(Progress::Cancelled),
            Err(_) => return Ok(Progress::Unavailable),
        };
        let stop = cancel.clone();
        let progress = self
            .file
            .db
            .lock()
            .map_err(|_| StorageError::Artifact(UNAVAILABLE))?
            .begin_artifact_transfer(
                item,
                &approval.delivery().destination.id,
                &key,
                factory_types::current_unix_millis(),
                move || stop.cancel(),
            )?;
        if progress != Progress::Sending {
            return Ok(progress);
        }
        item.progress = progress;
        item.attempts += 1;
        Ok(match host.deliver_artifact(&approval, bytes, cancel) {
            Outcome::Confirmed { .. } => Progress::Confirmed,
            Outcome::Retryable {} => Progress::Retryable,
            Outcome::Rejected {} => Progress::Rejected,
            Outcome::Partial {} => Progress::Partial,
            Outcome::Unknown {} => Progress::Unknown,
            // Local cancellation can win the race with a remote acknowledgement.
            // Preserve this write across a renewed grant to the same destination.
            Outcome::Cancelled {} if cancel.is_cancelled() || !approval.active(host) => {
                Progress::Unknown
            }
            Outcome::Cancelled {} => Progress::Cancelled,
        })
    }
}

#[derive(Clone)]
pub struct Page {
    host: Weak<ModuleHost>,
    pub profile: String,
    pub project: String,
    pub review: Review,
}

pub async fn review(module: String, project: u64) -> Result<Page, &'static str> {
    let db = super::retention::database().ok_or(UNAVAILABLE)?;
    let HostState::Ready(host) = module_host_slot().state() else {
        return Err(UNAVAILABLE);
    };
    let worker = host.clone();
    let saves = crate::module_pages::pane_saves();
    let page = spawn_blocking_task(move || {
        // Include the last destination and credential edits in this review.
        saves.wait_for(&module);
        let (profile, name) = {
            let db = db.lock().ok()?;
            let path = db
                .path()
                .filter(|path| worker.uses_artifact_database(path))?;
            let profile = db
                .profile()
                .and_then(|p| p.name())
                .map(str::to_owned)
                .unwrap_or_else(|| path.parent().unwrap_or(path).display().to_string());
            let name = db
                .list_projects()
                .ok()?
                .into_iter()
                .find(|p| p.id == project)?
                .name;
            (profile, name)
        };
        Some(Page {
            host: Arc::downgrade(&worker),
            profile,
            project: name,
            review: worker.review_artifacts(project, &module).ok()?,
        })
    })
    .await
    .ok()
    .flatten()
    .ok_or(UNAVAILABLE)?;
    is_current_host(&host).then_some(page).ok_or(CHANGED)
}

#[derive(Clone)]
pub struct Version {
    pub label: String,
    run: String,
    version: String,
}

impl Page {
    fn host(&self) -> Result<Arc<ModuleHost>, &'static str> {
        self.host.upgrade().filter(is_current_host).ok_or(CHANGED)
    }

    pub async fn apply(self, scope: Option<Scope>) -> Result<(), &'static str> {
        let host = self.host()?;
        spawn_blocking_task(move || host.set_artifact_access(&self.review, scope))
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| CHANGED)
    }

    /// No preview action sends data. This list and the version labels are local.
    pub async fn history(&self) -> Result<Vec<Version>, &'static str> {
        let db = super::retention::database().ok_or(UNAVAILABLE)?;
        let host = self.host()?;
        let grant = self.review.approved.clone().ok_or(CHANGED)?;
        spawn_blocking_task(move || {
            host.granted_artifact_offer(&grant).map_err(|_| CHANGED)?;
            let db = db.lock().map_err(|_| UNAVAILABLE)?;
            if !db
                .path()
                .is_some_and(|path| host.uses_artifact_database(path))
            {
                return Err(CHANGED);
            }
            let scope = grant.scope();
            let versions = db
                .artifact_catalog(grant.project(), "")
                .map_err(|_| UNAVAILABLE)?;
            Ok(versions
                .into_iter()
                .filter(|(_, v)| {
                    scope.includes(&v.media_type)
                        && !(scope.contents && (v.sensitive || v.expired_at.is_some()))
                })
                .map(|(number, v)| Version {
                    label: format!(
                        "Run #{number} · {} · {} · {} bytes · {}",
                        v.name, v.media_type, v.byte_count, v.version_id
                    ),
                    run: v.run_id,
                    version: v.version_id,
                })
                .collect())
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    pub async fn send(&self, version: Version) -> Result<&'static str, &'static str> {
        let db = super::retention::database().ok_or(UNAVAILABLE)?;
        let host = self.host()?;
        let item = Candidate {
            grant: self.review.approved.clone().ok_or(CHANGED)?,
            run: version.run,
            version: version.version,
        };
        spawn_blocking_task(move || item.admit(db, &host, false)?.enqueue())
            .await
            .map_err(|_| UNAVAILABLE)?
    }
}

#[cfg(test)]
mod tests;
