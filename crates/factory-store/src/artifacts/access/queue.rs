//! One worker per open profile. SQLite is the queue. A wake-up can be
//! coalesced, interrupted or lost at shutdown without losing a delivery.
use super::*;
use factory_modules::{HOST_START_LIMIT, HostStart};
use factory_types::current_unix_millis;
use std::time::Duration;

const BACKOFF_MS: [i64; 3] = [1_000, 5_000, 30_000];

pub(super) fn recipient(grant: &Grant) -> ArtifactRecipient {
    ArtifactRecipient {
        module: grant.module().to_owned(),
        grant: grant.revision().to_owned(),
        binding: grant.binding().to_owned(),
        destination: grant.destination().map(str::to_owned),
        contents: grant.scope().contents,
    }
}

pub(crate) fn watch(db: &Database, slot: ModuleHostSlot, start: HostStart, host: &Arc<ModuleHost>) {
    let database = Arc::downgrade(db);
    // Serialize listener installation before starting the worker's host
    // timeout. A newer start might have acquired the database first.
    let Ok(mut db) = db.lock() else { return };
    if !slot.can_start_artifact_delivery(start) {
        return;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let expected = Arc::downgrade(host);
    let current = slot.clone();
    let worker = std::thread::Builder::new()
        .name("artifact publishing".into())
        .spawn(move || {
            // The listener is installed before the host is published. Never
            // resume an old database with a replacement host.
            let Ok(host) = current.wait(HOST_START_LIMIT, &|| false) else {
                return;
            };
            if !expected.ptr_eq(&Arc::downgrade(&host)) {
                return;
            }
            while !host.artifact_delivery_stopped() {
                let busy = {
                    let Some(db) = database.upgrade() else { break };
                    match drain(&db, &host) {
                        Ok(busy) => busy,
                        Err(_) => {
                            log::warn!(target: "bruk::artifacts", "delivery.deferred");
                            true
                        }
                    }
                };
                if busy {
                    if matches!(
                        rx.recv_timeout(Duration::from_secs(1)),
                        Err(mpsc::RecvTimeoutError::Disconnected)
                    ) {
                        break;
                    }
                } else if rx.recv().is_err() {
                    break;
                }
            }
        });
    if worker.is_err() {
        log::warn!(target: "bruk::artifacts", "delivery.unavailable");
        return;
    }
    let owner = Arc::downgrade(host);
    let expected = owner.clone();
    db.on_artifact_ready(
        move |project, media| {
            let HostState::Ready(host) = slot.state() else {
                return vec![];
            };
            if !expected.ptr_eq(&Arc::downgrade(&host)) {
                return vec![];
            }
            host.automatic_artifact_grants(project, media)
                .iter()
                .map(recipient)
                .collect()
        },
        move |project| {
            if let Some(host) = owner.upgrade() {
                host.forget_artifact_project(project);
            }
        },
        tx,
    );
}

fn drain(db: &Database, host: &ModuleHost) -> Result<bool, StorageError> {
    let database = || db.lock().map_err(|_| StorageError::Artifact(UNAVAILABLE));
    let pending = {
        let db = database()?;
        if !db
            .path()
            .is_some_and(|path| host.uses_artifact_database(path))
        {
            return Ok(false);
        }
        db.pending_artifact_transfers()?
    };
    let mut waiting = false;
    for mut item in pending {
        if host.artifact_delivery_stopped() {
            break;
        }
        let mut progress = if item.progress == Progress::Sending {
            // The previous process crossed the durable write boundary. A
            // receipt can precede the final progress update. Without proof
            // of acceptance, never silently repeat the request.
            let confirmed = item.recipient.contents
                && item.receipt_key.as_deref().is_some_and(|key| {
                    host.confirmed_artifact_delivery(key)
                        .ok()
                        .flatten()
                        .as_deref()
                        == Some(&item.id)
                });
            if confirmed {
                Progress::Confirmed
            } else {
                Progress::Unknown
            }
        } else if let Some(grant) = host
            .artifact_grant(item.project, &item.recipient.module)
            .filter(|grant| {
                grant.revision() == item.recipient.grant
                    && grant.binding() == item.recipient.binding
                    && grant.scope().contents == item.recipient.contents
            })
        {
            // External packages register after built-ins at startup.
            if item.next_attempt_ms > current_unix_millis()
                || !host.artifact_exporter_ready(&item.recipient.module)
            {
                waiting = true;
                continue;
            }
            let candidate = Candidate {
                grant,
                run: item.run.clone(),
                version: item.version.clone(),
            };
            match candidate.admit(db.clone(), host, item.automatic) {
                Ok(job) => job.dispatch(host, &mut item, &CancelToken::new())?,
                Err(UNAVAILABLE) => Progress::Unavailable,
                Err(_) => Progress::Cancelled,
            }
        } else {
            Progress::Cancelled
        };

        if host.artifact_delivery_stopped() {
            // Leave unsent work pending. A write in flight may already be
            // accepted. The next host will check its exact receipt.
            break;
        }
        let mut next = 0;
        if progress == Progress::Retryable
            && let Some(delay) = BACKOFF_MS.get(item.attempts.saturating_sub(1) as usize)
        {
            progress = Progress::Queued;
            next = current_unix_millis() + delay;
            waiting = true;
        }
        database()?.finish_artifact_transfer(&item, progress, next)?;
    }
    Ok(waiting)
}
