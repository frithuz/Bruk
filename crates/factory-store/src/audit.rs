//! Project evidence preferences and run views. A preview owns the signed bytes and
//! originating database so a change of run or profile cannot redirect it.
use std::sync::{Arc, Mutex};

pub use factory_storage::AuditPreferences as Preferences;
use factory_storage::{ProjectDatabase, StorageError, TwoStoreSecrets};
use factory_types::ProjectId;
use nsh_core::{
    file_dialog::{FileFilter, SaveDialog},
    prelude::*,
};

use crate::{
    jobs::{run_in_background, spawn_blocking_task},
    runs::view::run_views,
    shell::set_status_message,
    state::core,
};

type Database = Arc<Mutex<ProjectDatabase>>;

fn database() -> Option<Database> {
    core().with_untracked(|c| c.db.clone())
}

pub fn active_run_id() -> Option<String> {
    run_views().with(|views| {
        views
            .workflow_run_slots
            .get(&views.active_workflow_run_key)
            .cloned()
    })
}

#[derive(Clone, PartialEq, Eq)]
pub struct Status {
    pub local: String,
    pub delivery: String,
    pub problem: bool,
    pub available: bool,
}

fn read_status(db: &ProjectDatabase, id: &str) -> Option<Status> {
    let local = db.audit_status(id).ok()?;
    let delivery = db
        .audit_delivery_status(id)
        .unwrap_or_else(|_| "Delivery status unavailable. Check local storage and refresh.".into());
    Some(Status {
        local: local.summary,
        delivery,
        problem: local.problem,
        available: local.available,
    })
}

/// Read independently of the workflow's own status and diagnostic traces.
pub async fn status(id: String) -> Status {
    let db = database();
    spawn_blocking_task(move || read_status(&*db?.lock().ok()?, &id))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| Status {
            local: "Cannot read audit evidence. Check local storage and refresh.".into(),
            delivery: "Delivery status unknown.".into(),
            available: false,
            problem: true,
        })
}

const UNAVAILABLE: &str = "Cannot read evidence settings. Check local storage.";

pub async fn preferences(project: ProjectId) -> Result<Preferences, &'static str> {
    let db = database().ok_or(UNAVAILABLE)?;
    spawn_blocking_task(move || db.lock().ok().map(|db| db.audit_preferences(project)))
        .await
        .ok()
        .flatten()
        .ok_or(UNAVAILABLE)
}

pub async fn save_preferences(
    project: ProjectId,
    git_identity: bool,
    destination: Option<String>,
    authorization: String,
) -> Result<Preferences, &'static str> {
    let authorization = secrecy::SecretString::from(authorization);
    let db = database().ok_or(UNAVAILABLE)?;
    spawn_blocking_task(move || {
        db.save_audit_preferences(project, git_identity, destination, authorization)
            .map_err(|err| match err {
                StorageError::Audit(message) => message,
                _ => "Cannot save evidence settings. Check local storage and try again.",
            })
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

/// Recheck at the destructive action, even if the run view was never opened.
pub fn deletion_warning(project: Option<ProjectId>) -> Option<String> {
    let db = database()?;
    db.lock().ok().and_then(|db| db.audit_delivery_warning(project).ok())
        .unwrap_or_else(|| Some("Audit delivery status is unavailable. Removing local evidence could lose undelivered records.".into()))
}

#[derive(Clone)]
pub struct Preview {
    db: Database,
    id: String,
    bytes: Arc<str>,
}

const PAGE: usize = 4096;

impl Preview {
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    pub fn pages(&self) -> usize {
        self.bytes.len().div_ceil(PAGE)
    }

    pub fn page(&self, page: usize) -> &str {
        page_text(&self.bytes, page)
    }

    fn save(&self, path: &std::path::Path) -> Result<(), &'static str> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Err("Choose a new .json file for the audit evidence.");
        }
        self.db
            .lock()
            .map_err(|_| "Audit storage unavailable.")?
            .save_audit_export(&self.id, self.bytes.as_bytes(), path)
            .map_err(|_| "Could not export audit evidence. Check storage and choose a new file.")
    }

    pub fn choose_file(self) {
        // Only a generated filename enters the native dialog. A run id
        // loaded from an older database is not necessarily safe as a path.
        let name = format!("bruk-audit-{}.json", factory_types::current_unix_millis());
        let answer = pick_save_path(
            SaveDialog::new()
                .title("Export Audit Evidence")
                .file_name(name)
                .filter(FileFilter::new("JSON", ["json"]))
                .button_label("Export"),
        );
        Owner::detached().run(|| {
            spawn(async move {
                let path = match answer.await {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(_) => return set_status_message("Cannot choose an audit evidence file."),
                };
                run_in_background(
                    "Exporting audit evidence",
                    move || self.save(&path),
                    |result| {
                        set_status_message(match result {
                            Ok(Ok(())) => "Saved audit evidence to a JSON file.",
                            Ok(Err(message)) => message,
                            Err(_) => "Cannot save audit evidence. Check local storage.",
                        })
                    },
                );
            });
        });
    }
}

fn page_text(bytes: &str, page: usize) -> &str {
    let start = page.saturating_mul(PAGE);
    let end = start.saturating_add(PAGE);
    &bytes[bytes.floor_char_boundary(start)..bytes.floor_char_boundary(end)]
}

pub async fn preview(id: String) -> Option<Preview> {
    let db = database()?;
    spawn_blocking_task(move || {
        let bytes = db.lock().ok()?.audit_export(&id).ok()?;
        let bytes = String::from_utf8(bytes).ok()?.into();
        Some(Preview { db, id, bytes })
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_preview_pages_cover_exactly_the_exported_utf8() {
        let contents = "A".repeat(PAGE - 1) + &"🌲".repeat(PAGE + 1);
        let pages: String = (0..contents.len().div_ceil(PAGE))
            .map(|index| page_text(&contents, index))
            .collect();
        assert_eq!(pages, contents);
        assert_eq!(page_text(&contents, usize::MAX), "");
    }

    #[test]
    fn audit_problems_are_visible_before_removal_and_reset_after_reopening() {
        use nsh_core::element::Runtime;
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db.register_project("app", temp.path(), "main", "").unwrap();
        drop(db);
        // Simulate missing records and a partial response. Never expose
        // free-form diagnostics even if the database contains credentials.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO audit_runs (run_id,project_id,count,head) VALUES ('sample',?1,1,'head')",
            [project.id as i64],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO audit_delivery
             (run_id,seq,profile,destination,issuer,host,repository_id,git_identity,checksum,queued_at,state,reason,rejected)
             VALUES ('sample',1,'profile','https://example.org/v1/logs','issuer','host','repo',0,'checksum',0,'partial','secret-value',1)"
        ).unwrap();
        drop(conn);
        crate::state::set_app_state(crate::tests::state_for(&path));
        assert!(deletion_warning(Some(project.id)).is_some());
        assert!(deletion_warning(Some(project.id + 1)).is_none());
        assert!(deletion_warning(None).is_some());
        let removal = crate::ProjectRemoval::review(project.id)
            .unwrap()
            .description();
        assert!(removal.contains("1 unresolved delivery"));
        assert!(removal.contains("1 run with recording problems"));
        assert!(!removal.contains("secret-value"));
        let db = database().unwrap();
        let status = read_status(&db.lock().unwrap(), "sample").unwrap();
        assert!(status.problem);
        assert!(status.delivery.contains("Partial acceptance"));
        assert!(!status.delivery.contains("secret-value"));
    }

    #[test]
    fn audit_status_never_claims_coverage_for_an_unknown_run() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let status = read_status(&db, "historical").unwrap();
        assert!(!status.available);
        assert!(status.local.contains("unknown"));
    }
}
