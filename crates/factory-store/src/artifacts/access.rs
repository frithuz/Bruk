//! The settings page and fresh capture notifications share one admission
//! path. The workflow can supply neither a grant nor a historical version.
use super::{Database, File, UNAVAILABLE, spawn_blocking_task};
use crate::host::{is_current_host, module_host_slot};
use factory_module_api::{CancelToken, artifact::Outcome};
pub use factory_modules::artifacts::Scope;
use factory_modules::{
    HostState, ModuleHost, ModuleHostSlot,
    artifacts::{Grant, Review},
};
use std::sync::{Arc, Weak, mpsc};
use uuid::Uuid;

const CHANGED: &str = "Access or destination changed. Review this project again.";

struct Candidate {
    grant: Grant,
    run: String,
    version: String,
}

/// Never call module code on the workflow thread. Only committed versions
/// wake the worker. In particular, opening a profile never scans its history.
pub(crate) fn watch(db: &Database, slot: ModuleHostSlot) {
    let (tx, rx) = mpsc::sync_channel::<Candidate>(128);
    let database = Arc::downgrade(db);
    let current = slot.clone();
    let worker = std::thread::Builder::new()
        .name("artifact publishing".into())
        .spawn(move || {
            while let Ok(item) = rx.recv() {
                let Some(db) = database.upgrade() else { break };
                let HostState::Ready(host) = current.state() else {
                    continue;
                };
                if let Ok(job) = item.admit(db, &host, true) {
                    job.dispatch(&host, &CancelToken::new());
                }
            }
        });
    if worker.is_err() {
        log::warn!(target: "bruk::artifacts", "delivery.unavailable");
        return;
    }
    if let Ok(mut db) = db.lock() {
        db.on_artifact_ready(move |project, run, version, media| {
            let HostState::Ready(host) = slot.state() else {
                return;
            };
            for grant in host.automatic_artifact_grants(project, media) {
                let item = Candidate {
                    grant,
                    run: run.into(),
                    version: version.into(),
                };
                if tx.try_send(item).is_err() {
                    log::warn!(target: "bruk::artifacts", "delivery.busy");
                }
            }
        });
    }
}

/// A job has passed the grant and destination checks. Keep the same grant
/// revision, delivery ID and immutable version through dispatch.
struct Job {
    grant: Grant,
    file: File,
    id: Uuid,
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
        if (automatic && !scope.automatic)
            || !scope.includes(&record.media_type)
            || (scope.contents && (record.sensitive || record.expired_at.is_some()))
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
            id: Uuid::new_v4(),
        })
    }
}

impl Job {
    fn dispatch(&self, host: &ModuleHost, cancel: &CancelToken) -> Outcome {
        let scope = self.grant.scope();
        if cancel.is_cancelled()
            || self.file.record.project_id != self.grant.project()
            || !scope.includes(&self.file.record.media_type)
        {
            return Outcome::Cancelled {};
        }
        let Ok(offer) = host.granted_artifact_offer(&self.grant) else {
            return Outcome::Cancelled {};
        };
        let Ok(approval) = self
            .file
            .approve_delivery(host, &offer, scope.access(), self.id)
        else {
            return Outcome::Rejected {};
        };
        let Ok(_revoke) = host.bind_artifact_approval(&self.grant, &approval) else {
            return Outcome::Cancelled {};
        };
        self.file.deliver(host, &approval, cancel)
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
        spawn_blocking_task(move || {
            let job = item.admit(db, &host, false)?;
            match job.dispatch(&host, &CancelToken::new()) {
                Outcome::Confirmed { .. } => Ok("Delivery confirmed."),
                Outcome::Cancelled {} => {
                    Err("Delivery stopped. Check access before sending again.")
                }
                _ => Err("Delivery unconfirmed. Check the destination before sending again."),
            }
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }
}

#[cfg(test)]
mod tests;
