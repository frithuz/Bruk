//! The two workers meet through the local version index. Neither waits for
//! the other. Confirmation can race a trace POST or arrive after a restart.
use super::*;
use factory_module_api::{
    artifact::{Execution, Role},
    telemetry::valid_id,
};
use factory_modules::artifacts::{ArtifactStep, ConfirmedLink, LinkPlan};
use factory_storage::{ArtifactStepLink, ProjectDatabase};
use std::sync::Mutex;

pub(super) fn install(host: &Arc<ModuleHost>, database: Weak<Mutex<ProjectDatabase>>) {
    let owner = Arc::downgrade(host);
    host.resolve_artifact_links_with(move |grant, step, end_ns| {
        let Some(host) = owner.upgrade() else {
            return LinkPlan::default();
        };
        let Some(db) = database.upgrade() else {
            return LinkPlan::default();
        };
        prepare(&host, &db, grant, step, end_ns).unwrap_or_default()
    });
}

fn prepare(
    host: &ModuleHost,
    db: &Database,
    grant: &Grant,
    step: &ArtifactStep,
    end_ns: u64,
) -> Option<LinkPlan> {
    if grant.project() != step.project
        || host.artifact_grant(step.project, grant.module()).as_ref() != Some(grant)
    {
        return None;
    }
    let files = {
        let db = db.lock().ok()?;
        if !host.uses_artifact_database(db.path()?) {
            return None;
        }
        db.artifact_step_files(step.project, &step.run, &step.attempt)
            .ok()?
    };
    let mut plan = LinkPlan::default();
    let mut pending = Vec::new();
    for (file, role) in files {
        if file.sensitive || !grant.scope().includes(&file.media_type) {
            continue;
        }
        let link = ArtifactStepLink {
            version: file.version_id,
            binding: grant.binding().into(),
            execution: host.telemetry.step_execution_id(&step.attempt),
            end_ns,
            role: role.into(),
        };
        let item = db.lock().ok()?.confirmed_step_transfer(&link).ok()?;
        match item {
            Some(item) => {
                if let Some(reference) = confirmed(host, db, &link, &item) {
                    plan.ready.push(reference);
                }
            }
            None => pending.push(link),
        }
    }
    if !pending.is_empty() {
        let db = db.clone();
        plan.delivered = Some(Box::new(move || {
            if let Ok(db) = db.lock() {
                let _ = db.record_artifact_links(&pending);
            }
        }));
    }
    Some(plan)
}

fn confirmed(
    host: &ModuleHost,
    db: &Database,
    link: &ArtifactStepLink,
    item: &ArtifactTransfer,
) -> Option<ConfirmedLink> {
    let grant = status::grant_for(host, item)?;
    if !grant.scope().links || !valid_id(&link.execution, 16) || link.end_ns == 0 {
        return None;
    }
    let role = match link.role.as_str() {
        "producer" => Role::Producer,
        "reviewer" => Role::Reviewer,
        "consumer" => Role::Consumer,
        _ => return None,
    };
    let record = db
        .lock()
        .ok()?
        .artifact_version(item.project, &item.run, &item.version)
        .ok()??;
    let job = Job {
        grant: grant.clone(),
        file: File {
            db: db.clone(),
            record,
            previous: None,
        },
    };
    let (approval, _guard) = job
        .authorize(host, &CancelToken::new(), Uuid::parse_str(&item.id).ok()?)
        .ok()?;
    if item.receipt_key.as_ref() != Some(&approval.receipt_key()) {
        return None;
    }
    let execution = Execution {
        role,
        run_id: host.telemetry.opaque("run", &item.run),
        step_execution_id: link.execution.clone(),
    };
    host.artifact_link(&grant, &approval, execution, link.end_ns)
}

pub(super) fn send_confirmed(db: &Database, host: &ModuleHost) -> Result<(), StorageError> {
    let database = || db.lock().map_err(|_| StorageError::Artifact(UNAVAILABLE));
    let links = database()?.confirmed_artifact_links()?;
    for link in links {
        let Some(item) = database()?.confirmed_step_transfer(&link)? else {
            continue;
        };
        if let Some(reference) = confirmed(host, db, &link, &item) {
            host.attach_artifact_link(&reference, || {
                database()
                    .and_then(|db| db.claim_artifact_link(&link))
                    .unwrap_or(false)
            });
        }
    }
    Ok(())
}
