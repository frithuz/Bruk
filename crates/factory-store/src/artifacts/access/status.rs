//! Local archive history and operator actions, independent of the workflow,
//! collector and audit delivery. Never query an exporter to render a row.
use super::*;
use crate::artifacts::{Row, retention::database};
use factory_modules::artifacts::Offer;
use factory_storage::ProjectDatabase;
use std::{collections::BTreeSet, sync::Mutex};

const READ_ERROR: &str = "Cannot read archive status. Check storage and refresh.";
const STALE: &str = "Delivery changed. Refresh to check the latest attempt.";
const NO_SOURCE: &str = "Cannot verify the original file. No delivery was queued.";

#[derive(Clone)]
pub enum Selection {
    Step {
        project: u64,
        run: String,
        versions: BTreeSet<String>,
        database: Weak<Mutex<ProjectDatabase>>,
    },
    Destination {
        project: u64,
        module: String,
        offer: Option<Offer>,
        approved: Option<String>,
        host: Weak<ModuleHost>,
    },
}

impl Selection {
    pub fn step(rows: &[Row]) -> Option<Self> {
        let mut files = rows.iter().filter_map(|row| row.file.as_ref());
        let file = files.next()?;
        let versions = std::iter::once(file)
            .chain(files)
            .map(|f| f.version().to_owned())
            .collect();
        Some(Self::Step {
            project: file.record.project_id,
            run: file.record.run_id.clone(),
            versions,
            database: Arc::downgrade(&file.db),
        })
    }

    pub fn destination(page: &Page) -> Self {
        let review = &page.review;
        Self::Destination {
            project: review.project,
            module: review.module.clone(),
            offer: review.offer.clone(),
            approved: review.approved.as_ref().map(|g| g.revision().to_owned()),
            host: page.host.clone(),
        }
    }

    pub async fn load(self) -> Result<Vec<Status>, &'static str> {
        let db = database().ok_or(READ_ERROR)?;
        let host = module_host_slot().current().filter(is_current_host);
        spawn_blocking_task(move || self.read(&db, host.as_deref()))
            .await
            .map_err(|_| READ_ERROR)?
    }

    pub(super) fn read(
        &self,
        db: &Database,
        host: Option<&ModuleHost>,
    ) -> Result<Vec<Status>, &'static str> {
        let (project, run, module) = match self {
            Self::Step {
                project,
                run,
                database,
                ..
            } if database.ptr_eq(&Arc::downgrade(db)) => (*project, Some(run.as_str()), None),
            Self::Destination {
                project,
                module,
                host: expected,
                ..
            } if host.is_some_and(|host| std::ptr::eq(expected.as_ptr(), host)) => {
                (*project, None, Some(module.as_str()))
            }
            _ => return Err(CHANGED),
        };
        let versions = db
            .lock()
            .map_err(|_| READ_ERROR)?
            .archive_status(project, run, module)
            .map_err(|_| READ_ERROR)?;
        let mut rows = Vec::new();
        for version in versions {
            if matches!(self, Self::Step { versions, .. } if !versions.contains(&version.id)) {
                continue;
            }
            // A module can point at a different recipient now. Show the
            // unsent current destination alongside the original history.
            let previous = |item: &ArtifactTransfer| match self {
                Self::Destination {
                    offer: Some(offer), ..
                } => {
                    // Some exporters retain a public ID across endpoint edits.
                    // A confirmation for the old endpoint cannot cover the new one.
                    match &item.receipt_key {
                        Some(key) => *key != offer.receipt_key(&item.version, &item.sha256),
                        None => item.recipient.destination.as_ref() != Some(&offer.destination.id),
                    }
                }
                _ => false,
            };
            if version.deliveries.iter().all(previous) {
                let target = match self {
                    Self::Step { .. } => "No archive delivery".into(),
                    Self::Destination { module, offer, .. } => recipient(
                        host,
                        module,
                        offer.as_ref().map(|o| o.destination.id.as_str()),
                    ),
                };
                let (state, hint) = if version.expired {
                    (
                        "Unavailable",
                        "The local file expired. Only the inventory remains.",
                    )
                } else {
                    (
                        "Local only",
                        "Review access and choose a version in Settings › Modules to publish.",
                    )
                };
                rows.push(Status {
                    label: format!("{state} · {target} · Version {} · No attempts", version.id),
                    hint,
                    action: None,
                    item: None,
                    database: Arc::downgrade(db),
                });
            }
            for item in version.deliveries {
                let active = host.is_some_and(|host| {
                    grant_for(host, &item).is_some()
                        && host.artifact_exporter_ready(&item.recipient.module)
                }) && match self {
                    Self::Step { .. } => true,
                    Self::Destination { approved, .. } => {
                        approved.as_ref() == Some(&item.recipient.grant)
                    }
                };
                let mut target = recipient(
                    host,
                    &item.recipient.module,
                    item.recipient.destination.as_deref(),
                );
                if previous(&item) {
                    target = format!("Previous destination · {target}");
                }
                rows.push(Status::delivery(item, target, version.expired, active, db));
            }
        }
        Ok(rows)
    }
}

fn recipient(host: Option<&ModuleHost>, module: &str, destination: Option<&str>) -> String {
    let label = format!(
        "{module} · {}",
        destination.unwrap_or("Destination unavailable")
    );
    match host {
        Some(host) => host.redact_archive_status(&label),
        None => label,
    }
}

pub(super) fn grant_for(host: &ModuleHost, item: &ArtifactTransfer) -> Option<Grant> {
    host.artifact_grant(item.project, &item.recipient.module)
        .filter(|grant| {
            grant.revision() == item.recipient.grant
                && grant.binding() == item.recipient.binding
                && grant.scope().contents == item.recipient.contents
                && grant
                    .destination()
                    .is_none_or(|d| Some(d) == item.recipient.destination.as_deref())
        })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Cancel,
    Retry,
    Review,
}

#[derive(Clone)]
pub struct Status {
    pub label: String,
    pub hint: &'static str,
    pub action: Option<Action>,
    item: Option<ArtifactTransfer>,
    database: Weak<Mutex<ProjectDatabase>>,
}

impl PartialEq for Status {
    fn eq(&self, other: &Self) -> bool {
        self.label == other.label
            && self.hint == other.hint
            && self.action == other.action
            && self.item == other.item
            && self.database.ptr_eq(&other.database)
    }
}

impl Status {
    fn delivery(
        item: ArtifactTransfer,
        target: String,
        expired: bool,
        active: bool,
        db: &Database,
    ) -> Self {
        use Progress::*;
        let payload = if item.recipient.contents {
            "File and inventory"
        } else {
            "Inventory only"
        };
        let last = item
            .last_attempt_utc()
            .map_or_else(|| "No attempts".into(), |at| format!("Last attempt {at}"));
        let (state, mut hint) = match item.progress {
            Queued => ("Queued", "Waiting to send. You can cancel this delivery."),
            Sending => (
                "In progress",
                "Cancelling cannot recall data already received.",
            ),
            Confirmed => (
                "Confirmed",
                "The archive acknowledged this delivery. No action needed.",
            ),
            Retryable => (
                "Retries exhausted",
                "Check the destination before retrying.",
            ),
            Rejected => (
                "Rejected",
                "Check the destination and its credentials before retrying.",
            ),
            Unknown => (
                "Unknown",
                "The destination may have accepted this version. Check before retrying.",
            ),
            Partial => (
                "Partial",
                "The destination accepted part of this delivery. Check what arrived.",
            ),
            Cancelled => ("Cancelled", "No further attempts are scheduled."),
            Unavailable => (
                "Unavailable",
                "Check that the original file is still available.",
            ),
        };
        let action = match item.progress {
            Queued | Sending => Some(Action::Cancel),
            Confirmed => None,
            _ if expired && item.recipient.contents => {
                hint = "The local file expired. Check the archive for any earlier copy.";
                None
            }
            _ if !active => {
                hint =
                    "Original access unavailable. Review this destination in Settings › Modules.";
                None
            }
            Partial | Unknown => Some(Action::Review),
            _ => Some(Action::Retry),
        };
        Self {
            label: format!(
                "{state} · {target} · {payload} · Version {} · {last}",
                item.version
            ),
            hint,
            action,
            item: Some(item),
            database: Arc::downgrade(db),
        }
    }

    pub async fn perform(self, accept_duplicate: bool) -> Result<&'static str, &'static str> {
        let db = database()
            .filter(|db| self.database.ptr_eq(&Arc::downgrade(db)))
            .ok_or(STALE)?;
        let host = module_host_slot().current().filter(is_current_host);
        let saves = crate::module_pages::pane_saves();
        spawn_blocking_task(move || {
            let item = self.item.ok_or(STALE)?;
            match self.action {
                Some(Action::Cancel) => cancel(&db, &item),
                Some(Action::Review) if !accept_duplicate => {
                    Err("Check the archive before repeating this delivery.")
                }
                Some(Action::Retry | Action::Review) => {
                    saves.wait_for(&item.recipient.module);
                    retry(db, host.as_deref().ok_or(CHANGED)?, &item, accept_duplicate)
                }
                None => Err(STALE),
            }
        })
        .await
        .map_err(|_| READ_ERROR)?
    }
}

pub(super) fn cancel(db: &Database, item: &ArtifactTransfer) -> Result<&'static str, &'static str> {
    let mut db = db.lock().map_err(|_| READ_ERROR)?;
    if item.progress == Progress::Queued
        && db
            .finish_artifact_transfer(item, Progress::Cancelled, 0)
            .map_err(|_| READ_ERROR)?
    {
        return Ok("Pending delivery cancelled.");
    }
    if item.progress == Progress::Sending
        && let Some(stop) = db.take_artifact_stop(item)
    {
        drop(db);
        stop();
        return Ok("Stop requested. Check the archive for data already received.");
    }
    Err(STALE)
}

pub(super) fn retry(
    db: Database,
    host: &ModuleHost,
    item: &ArtifactTransfer,
    accept_duplicate: bool,
) -> Result<&'static str, &'static str> {
    let grant = grant_for(host, item).ok_or(CHANGED)?;
    let job = Candidate {
        grant,
        run: item.run.clone(),
        version: item.version.clone(),
    }
    .admit(db.clone(), host, item.automatic)?;
    if job.file.digest() != item.sha256
        || (item.recipient.contents && job.file.read(&job.file.record).is_err())
    {
        return Err(NO_SOURCE);
    }
    db.lock()
        .map_err(|_| READ_ERROR)?
        .retry_artifact_transfer(item, accept_duplicate)
        .map_err(|error| match error {
            StorageError::Artifact(message) => message,
            _ => READ_ERROR,
        })?;
    Ok("Retry queued for this destination.")
}

pub fn deletion_warning(project: Option<u64>) -> Option<String> {
    // A copied profile awaiting a decision cannot send artifacts, but
    // removing a project would still discard its pending deliveries.
    let db =
        crate::state::core().with_untracked(|c| if c.demo_mode { None } else { c.db.clone() })?;
    warning(&db, project)
}

pub(super) fn warning(db: &Database, project: Option<u64>) -> Option<String> {
    let count = db
        .lock()
        .ok()
        .and_then(|db| db.pending_archive_count(project).ok());
    archive_warning(count)
}

pub(crate) fn archive_warning(count: Option<u32>) -> Option<String> {
    let pending = match count {
        Some(0) => return None,
        Some(1) => "You will lose 1 pending archive delivery.".to_owned(),
        Some(n) => format!("You will lose {n} pending archive deliveries."),
        None => "Archive status unavailable. You may lose pending deliveries.".to_owned(),
    };
    Some(format!(
        "{pending} Deleting local files cannot recall copies already delivered."
    ))
}
