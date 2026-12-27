//! Archive changes which projects can do work. Keep their records loaded for
//! usage, retention, credential scopes and restoring the same registration.
use super::{core, removal::active_work, removal::exporting_project, update_app_state};
use crate::{
    chats::chats,
    inbox::inbox,
    project_settings::project_settings,
    runs::{held_back, hold::held_runs},
    shell::{ActiveView, set_status_message},
};
use factory_storage::ProjectDatabase;
use factory_types::{Project, ProjectId};
use nsh_core::prelude::*;
use std::sync::{Arc, Mutex};

const UNAVAILABLE: &str =
    "Cannot check the saved project or its work. Check local storage and reopen Bruk.";
const CHANGED: &str = "The project changed. Review it again before continuing.";
const BUSY: &str = "Finish or stop active runs and chats first. Check Run history for paused, held or interrupted runs and the Inbox for pending decisions. Bruk leaves this project in the sidebar until you resolve them.";

pub struct ProjectArchive {
    db: Arc<Mutex<ProjectDatabase>>,
    project: Project,
    restoring: bool,
    automatic: bool,
}

impl ProjectArchive {
    pub fn review(id: ProjectId, restoring: bool) -> Result<Self, String> {
        let (db, project) = core().with_untracked(|c| {
            if c.demo_mode {
                return Err("Turn off Demo Mode to manage archived projects.");
            }
            let project = if restoring {
                c.archived_projects.get(&id)
            } else {
                c.factory.project(id)
            };
            Ok((
                c.db.clone().ok_or(UNAVAILABLE)?,
                project.cloned().ok_or(CHANGED)?,
            ))
        })?;
        if untracked(|| exporting_project(id)) {
            return Err("Wait for the records export to finish.".into());
        }
        let automatic = project_settings().with_untracked(|state| {
            if state.unreadable_settings.contains(&id) {
                return Err(UNAVAILABLE);
            }
            let settings = state
                .project_settings
                .get(&project.name)
                .ok_or(UNAVAILABLE)?;
            if settings.archived != restoring {
                return Err(CHANGED);
            }
            Ok(settings.auto_start_matching_work)
        })?;
        if restoring {
            if !project.root_path.is_dir() {
                return Err(format!(
                    "Bruk can’t find the checkout for “{}”. Reconnect its drive or put the original checkout back at the path below, then choose Restore again. The project stays archived.\n\n{}",
                    project.name,
                    project.root_path.display()
                ));
            }
        } else {
            let held = held_runs().with_untracked(|h| {
                h.runs.values().any(|r| r.saved.project_id == id)
                    || h.interrupted.values().any(|r| r.saved.project_id == id)
            });
            let paused_chat = core().with_untracked(|core| {
                chats().with_untracked(|c| {
                    c.chat_sessions
                        .values()
                        .any(|chat| chat.project_id == id && core.pause.will_resume_chat(&chat.id))
                })
            });
            if paused_chat {
                return Err("A chat in this project is paused. Choose Resume All Work in the Inbox or menu bar, then finish or stop the chat before archiving.".into());
            }
            if active_work(id, &db)? != (0, 0)
                || held
                || inbox().with_untracked(|i| {
                    i.inbox
                        .pending
                        .iter()
                        .any(|item| item.project_name == project.name)
                })
                || db
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .unfinished_project_runs(id)
                    .map_err(|_| UNAVAILABLE)?
                    != 0
            {
                return Err(BUSY.into());
            }
        }
        Ok(Self {
            db,
            project,
            restoring,
            automatic,
        })
    }

    pub fn title(&self) -> String {
        let verb = if self.restoring { "Restore" } else { "Archive" };
        format!("{verb} “{}”?", self.project.name)
    }

    pub fn can_resume(&self) -> bool {
        self.restoring && self.automatic
    }

    pub fn description(&self) -> String {
        let path = self.project.root_path.display();
        if self.restoring {
            let resume = if self.automatic {
                "\n\nRestore and Resume also turns automatic starts back on. Matching work may start at the next check."
            } else {
                ""
            };
            format!(
                "Bruk will reopen this project with its saved work and settings at\n{path}\n\nScheduled source checks can resume. Restore leaves automatic starts off. You can turn them on in Project Settings › Issues & intake.{resume}"
            )
        } else {
            format!(
                "Bruk will hide this project from the sidebar and Open Recent, and pause source checks and automatic starts. The checkout stays at\n{path}\n\nYour history, chats, settings, credentials and usage stay in Bruk. Normal retention still applies. Restore it from Register Project › Archived projects.\n\nBefore archiving, finish or stop active runs and chats. Resolve pending Inbox decisions and any paused, held or interrupted runs first."
            )
        }
    }

    /// A native alert can stay open across a profile change or a new run.
    pub fn confirm(self, resume: bool) {
        let id = self.project.id;
        let current = match Self::review(id, self.restoring) {
            Ok(current) => current,
            Err(message) => return set_status_message(message),
        };
        if !Arc::ptr_eq(&current.db, &self.db)
            || self.project != current.project
            || self.automatic != current.automatic
            || (resume && !self.can_resume())
        {
            return set_status_message(CHANGED);
        }
        let name = &self.project.name;
        let saved = project_settings().with_untracked(|state| {
            let db = self.db.lock().map_err(|_| UNAVAILABLE)?;
            db.set_project_archived(&self.project, &state.project_settings[name], !self.restoring, resume)
                .map_err(|err| {
                    log::error!(target: "bruk::projects", "project.archive_failed project_id={id} err={}", err.diagnostic());
                    "Could not save the project. Check local storage and try again."
                })
        });
        match saved {
            Ok(true) => {}
            Ok(false) => return set_status_message(CHANGED),
            Err(message) => return set_status_message(message),
        }
        update_app_state(|s| {
            let settings = s
                .settings
                .project_settings
                .get_mut(name)
                .expect("reviewed project");
            settings.archived = !self.restoring;
            held_back::reset_after_reload(name);
            s.forms.registration_error = None;
            if self.restoring {
                settings.auto_start_matching_work = resume;
                s.core.archived_projects.remove(&id);
                s.core.factory.insert_project(self.project.clone());
                s.core.selected_project = Some(id);
                s.shell.expanded_projects.insert(id);
                let load_history = !s.workflows.workflows_overviews.contains_key(name);
                s.workflows
                    .reload_catalog_for_project(s.core, s.settings, name);
                if load_history {
                    crate::load::restore_workflow_history(s.workflows, &self.db, &self.project);
                }
                s.shell.active_view = ActiveView::Workspace;
                s.shell.status_message = Some(format!("Restored project “{name}”."));
            } else {
                s.workflows.catalog_reads.cancel(name);
                s.queues.discarded_syncs.extend(
                    s.queues
                        .syncing
                        .iter()
                        .filter(|key| key.project == *name)
                        .cloned(),
                );
                s.queues.cancel_start_checks(name);
                s.queues.persist_work_queue_by_name(s.core, name);
                s.core.factory.remove_project(id);
                s.core.archived_projects.insert(id, self.project.clone());
                s.shell.expanded_projects.remove(&id);
                s.shell.active_view = ActiveView::RegisterProject;
                s.shell.status_message = Some(format!(
                    "Archived project “{name}”. Automatic intake is paused."
                ));
                if s.core.selected_project != Some(id) {
                    return;
                }
                s.core.selected_project = s.core.factory.projects().first().map(|p| p.id);
            }
            s.workspace.run_open = false;
            s.workspace
                .follow_selected_project(s.core, s.run_views, s.held);
            s.queues.work_queue_selected_issue = None;
            s.workflows.workflows_selected_id = None;
            s.workflows.workflows_run_open = false;
            s.workflows.workflows_new_drawer_open = false;
            if s.core.selected_project.is_some() {
                s.queues.sync_selected_issue_for_active_project(s.core);
                s.workflows
                    .sync_selected_workflow_overview_for_active_project(s.core);
            }
        });
    }
}
