//! The decision belongs to the project and profile shown, even after a native
//! dialog yields to another window or automatic intake starts a run.
use super::{core, project_forms, project_removed};
use crate::{
    artifacts::access::status::archive_warning,
    chats::{chat_registry, chats},
    jobs::run_in_background,
    runs::{hold::held_runs, registry::runner_registry},
    secrets::handled_secrets,
    shell::set_status_message,
};
use factory_storage::{ProjectDatabase, storage::ProjectRemovalImpact};
use factory_types::ProjectId;
use nsh_core::{
    file_dialog::{FileFilter, SaveDialog},
    prelude::*,
};
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

type Database = Arc<Mutex<ProjectDatabase>>;
const CHANGED: &str = "The project changed. Review its records again before removing it.";
const UNAVAILABLE: &str = "Cannot check project records, active work or pending deliveries. Check local storage and try again.";
const EXPORT_FAILED: &str = "Could not export project records. The project is unchanged. Check storage and choose a new JSON file.";

pub struct ProjectRemoval {
    db: Database,
    shown: ProjectRemovalImpact,
    active: (usize, usize),
    archived: bool,
}

pub fn exporting_project(id: ProjectId) -> bool {
    project_forms().with(|f| f.exporting.contains(&id))
}

pub(super) fn active_work(id: ProjectId, db: &Database) -> Result<(usize, usize), &'static str> {
    let runs = runner_registry()
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .active_runs
        .values()
        .filter(|run| run.record.project_id == id && run.record.started_in(Some(db)))
        .count();
    let recovering = held_runs().with_untracked(|held| {
        held.interrupted
            .values()
            .filter(|run| run.saved.project_id == id && run.checking.is_some())
            .count()
    });
    let registry = chat_registry().lock().map_err(|_| UNAVAILABLE)?;
    let active_chats = chats().with_untracked(|c| {
        c.chat_sessions
            .values()
            .chain(c.deleted_chat_turns.values())
            .filter(|chat| {
                chat.project_id == id
                    && (chat.is_running()
                        || registry.active.contains_key(&chat.id)
                        || c.chat_git_busy.contains(&chat.id)
                        || c.chats_pruning.contains(&chat.id))
            })
            .count()
    });
    Ok((runs + recovering, active_chats))
}

fn count(n: u32, label: &str) -> String {
    let suffix = if n == 1 { "" } else { "s" };
    format!("{n} {label}{suffix}")
}

impl ProjectRemoval {
    pub fn review(id: ProjectId) -> Result<Self, &'static str> {
        let db = core().with_untracked(|c| c.db.clone()).ok_or(UNAVAILABLE)?;
        let active = active_work(id, &db)?;
        crate::chats::saves::flush();
        let shown = db
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .project_removal_impact(id)
            .map_err(|_| UNAVAILABLE)?;
        let archived = core().with_untracked(|c| c.archived_projects.contains_key(&id));
        let review = Self {
            db,
            shown,
            active,
            archived,
        };
        review.current().then_some(review).ok_or(CHANGED)
    }

    fn current(&self) -> bool {
        core().with_untracked(|c| {
            !c.using_sample_projects
                && c.db.as_ref().is_some_and(|db| Arc::ptr_eq(db, &self.db))
                && c.archived_projects.contains_key(&self.shown.id) == self.archived
                && c.registered_project(self.shown.id).is_some_and(|p| {
                    p.name == self.shown.name && p.root_path == Path::new(&self.shown.path)
                })
        }) && !untracked(|| exporting_project(self.shown.id))
    }

    pub fn can_remove(&self) -> bool {
        self.active == (0, 0)
    }

    pub fn title(&self) -> String {
        format!("Remove “{}” from Bruk?", self.shown.name)
    }

    pub fn description(&self) -> String {
        let s = &self.shown;
        let mut lines = vec![
            format!("Your repository and its files stay at\n{}", s.path),
            format!(
                "Bruk permanently deletes the project settings, work queue and usage history, along with these records.\n{} · {} · {}\n{} · {}",
                count(s.runs, "saved run"),
                count(s.chats, "chat"),
                count(s.artifacts, "artifact version"),
                count(s.credentials, "project credential"),
                count(s.audit_records, "audit record")
            ),
        ];
        if s.credentials > 0 {
            lines.push("Bruk deletes local credential references and project Keychain items. Values in external stores stay there.".into());
        }
        if !self.can_remove() {
            let (runs, chats) = self.active;
            lines.push(format!("Active runs: {runs}. Active chats: {chats}. Finish or stop active work before removing this project."));
        }
        if s.unfinished > 0 {
            lines.push(format!("Unfinished runs: {}. Removing the project discards recovery data for paused, held or interrupted runs.", s.unfinished));
        }
        lines.extend(archive_warning(Some(s.pending_archives)));
        lines.extend(s.audit_warning.clone());
        lines.push("Export Records saves run history, chat summaries, an artifact inventory and available signed audit evidence. It excludes credentials, transcripts and file contents.".into());
        lines.join("\n\n")
    }

    pub fn confirm(self) {
        if !self.can_remove()
            || !self.current()
            || active_work(self.shown.id, &self.db) != Ok((0, 0))
        {
            return set_status_message(CHANGED);
        }
        crate::chats::saves::flush();
        let deleted = {
            let Ok(db) = self.db.lock() else {
                return set_status_message(UNAVAILABLE);
            };
            db.delete_reviewed_project(&self.shown)
        };
        match deleted {
            Ok(true) => {
                if let Ok(mut registry) = runner_registry().lock() {
                    registry
                        .queue_items
                        .retain(|_, item| !item.in_project(Some(&self.db), &self.shown.name));
                }
                project_removed(self.shown.id, &self.shown.name);
            }
            Ok(false) => set_status_message(CHANGED),
            Err(err) => {
                log::error!(target: "bruk::projects", "project.remove_failed project_id={} err={}", self.shown.id, err.diagnostic());
                let message = "Could not remove the project. Check local storage and try again.";
                project_forms().update(|f| f.registration_error = Some(message.into()));
                set_status_message(message);
            }
        }
    }

    /// Export is a separate, non-destructive decision. Even success ends here.
    pub fn export(self) {
        if !self.current() {
            return set_status_message(CHANGED);
        }
        let answer = pick_save_path(
            SaveDialog::new()
                .title("Export Project Records")
                .file_name(format!(
                    "bruk-project-{}.json",
                    factory_types::current_unix_millis()
                ))
                .filter(FileFilter::new("JSON", ["json"]))
                .button_label("Export"),
        );
        spawn(async move {
            let path = match answer.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(_) => return set_status_message(EXPORT_FAILED),
            };
            if !self.current() {
                return set_status_message(CHANGED);
            }
            let id = self.shown.id;
            let db = self.db.clone();
            let secrets = handled_secrets();
            project_forms().update(|f| {
                f.exporting.insert(id);
            });
            set_status_message("Exporting project records…");
            run_in_background(
                "Exporting project records",
                move || {
                    crate::chats::saves::flush();
                    crate::runs::history::flush();
                    let bytes = db
                        .lock()
                        .map_err(|_| EXPORT_FAILED)?
                        .project_history(id)
                        .map_err(|_| EXPORT_FAILED)?;
                    if secrets.redactor().matches_bytes(&bytes) {
                        return Err(
                            "Export stopped because the records may contain a secret. The project is unchanged.",
                        );
                    }
                    write_new_file(&path, &bytes).map_err(|_| EXPORT_FAILED)
                },
                move |result| {
                    if !core().with_untracked(|c| {
                        c.db.as_ref().is_some_and(|db| Arc::ptr_eq(db, &self.db))
                    }) {
                        return;
                    }
                    project_forms().update(|f| {
                        f.exporting.remove(&id);
                    });
                    set_status_message(match result {
                        Ok(Ok(())) => {
                            "Exported project records. Choose Remove again to delete the project."
                        }
                        Ok(Err(message)) => message,
                        Err(_) => EXPORT_FAILED,
                    });
                },
            );
        });
    }
}

fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    Ok(())
}
