//! Building the app state: from the Bruk folder this machine uses, from a database, or for
//! first-launch setup, and with the sample projects of Demo Mode.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use factory_config::profile::Launch;
use factory_config::{
    AppPreferences, BrukHome, HomeEnvironment, InboxFilter, InboxState, PreferencesTab,
    ProjectSettings, ProjectSettingsTab, display_with_tilde,
};
use factory_github::{ProjectWorkQueue, WorkQueueViewMode, detect_git_remote_info};
use factory_machines::MachinesFleet;
use factory_secrets::{
    SecretFix, SecretProblem, SecretResolver, SecretStore, SecretsMetadataSnapshot, StoreStatus,
};
use factory_storage::{
    DashboardDataset, DashboardGranularity, PersistedWorkflowRun, ProjectDatabase, StorageError,
    WorkflowRunSummary, mcp_only_secrets_notice_body, migrate_plaintext_secrets,
    take_mcp_only_secrets_for_notice,
};
use factory_types::{Project, ProjectId, default_provider};
use factory_workflows::{
    BrukCatalog, FactoryState, ProjectWorkflowsOverview, RecentRunStatus, RunDetailTab,
    RunOutcomeDot, WorkflowRecentRun, WorkflowRunViewData, WorkflowsFilter, WorkflowsSort,
    sync_project_workflows_from_catalog,
};

use crate::chats::{Chats, load_chat_sessions};
use crate::dashboard::Dashboard;
use crate::home::HomeSetupDraft;
use crate::inbox::setup::McpProblemContext;
use crate::inbox::{Inbox, draft_defaults_for_selection};
use crate::machines::MachinesPage;
use crate::preferences::{PreferencesWindow, default_selected_provider_id};
use crate::project_settings::{ProjectSettingsState, apply_project_settings_to_queue};
use crate::projects::ProjectForms;
use crate::runs::hold::{HeldRuns, file_held_run_items};
use crate::runs::overview::RunsOverview;
use crate::runs::registry::runner_registry;
use crate::runs::view::RunViews;
use crate::secrets::Secrets;
use crate::shell::{ActiveView, Shell, landing_to_active_view};
use crate::state::{AppState, Core, PathLookup};
use crate::work_queue::Queues;
use crate::workflow_editor::WorkflowEditors;
use crate::workflows_overview::Workflows;
use crate::workspace::Workspace;

/// An absent database is normal before setup. A poisoned lock or failed
/// read means we cannot distinguish missing data from unreadable data.
fn read_db<T>(
    db: &Mutex<ProjectDatabase>,
    read: impl FnOnce(&ProjectDatabase) -> Result<T, StorageError>,
) -> Result<T, String> {
    let guard = db.lock().map_err(|err| err.to_string())?;
    read(&guard).map_err(|err| err.diagnostic())
}

impl AppState {
    pub(crate) fn from_launch(
        launch: Launch,
        path_lookup: PathLookup,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        if let Some(profile) = launch.profile() {
            factory_logging::system_log::startup(if profile.is_fresh() {
                "session"
            } else if profile.name().is_some() {
                "profile"
            } else {
                "release"
            });
            let span = factory_logging::boot_log::span("boot.store.db_open");
            // Fixtures, private sessions and memory-backed profiles never
            // consult the login Keychain or contact a delivery receiver.
            let persistent =
                !launch.is_isolated() && !profile.is_fresh() && !secret_store.is_memory();
            let mut result = ProjectDatabase::open_profile(profile);
            if persistent && let Ok(db) = &mut result {
                db.enable_audit_keychain();
            }
            if result.is_ok() {
                span.finish("ok=true");
            } else {
                span.finish_error("ok=false");
            }
            let state = Self::from_database_result_with_path(
                result,
                Some(profile.home().clone()),
                path_lookup,
                secret_store,
            );
            if persistent && let Some(db) = &state.core.db {
                ProjectDatabase::start_audit_delivery(db);
            }
            state
        } else {
            factory_logging::system_log::startup("setup");
            Self::awaiting_home_setup(
                launch
                    .release_environment()
                    .expect("only Release offers setup")
                    .clone(),
                launch.suggested_root().expect("waiting for a folder"),
                path_lookup,
                secret_store,
            )
        }
    }

    /// Opens a fixture outside desktop startup.
    #[cfg(test)]
    pub(crate) fn from_home(
        home: BrukHome,
        path_lookup: PathLookup,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        let db_span = factory_logging::boot_log::span("boot.store.db_open");
        let result = ProjectDatabase::open_home(&home);
        if result.is_ok() {
            db_span.finish("ok=true");
        } else {
            db_span.finish_error("ok=false");
        }
        Self::from_database_result_with_path(result, Some(home), path_lookup, secret_store)
    }

    /// The state with no Bruk folder open: no projects, nothing to run and nowhere to save.
    pub(crate) fn without_home(
        path_lookup: PathLookup,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        Self::build_for_mode(
            None,
            "Not set up yet".to_owned(),
            Vec::new(),
            AppPreferences::empty(),
            false,
            None,
            None,
            path_lookup,
            None,
            secret_store,
        )
    }

    pub(crate) fn awaiting_home_setup(
        environment: HomeEnvironment,
        suggested_root: &Path,
        path_lookup: PathLookup,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        let mut state = Self::without_home(path_lookup, secret_store);
        state.shell.home_setup = Some(HomeSetupDraft {
            root_input: display_with_tilde(suggested_root),
            environment,
            error: None,
        });
        state
    }

    pub(crate) fn from_database_result_with_path(
        result: Result<ProjectDatabase, StorageError>,
        home: Option<BrukHome>,
        path_lookup: PathLookup,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        let (db, db_path_display, persisted_projects, persisted_prefs, status_message, reg_error) =
            match result {
                Ok(db) => {
                    let db_path_display = db
                        .path()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| ":memory:".to_owned());
                    let (projects, mut status_message) = {
                        let span = factory_logging::boot_log::span("boot.store.db_list_projects");
                        match db.list_projects() {
                            Ok(projects) => {
                                span.finish(format!("count={}", projects.len()));
                                (projects, None)
                            }
                            Err(err) => {
                                span.finish_error("ok=false");
                                log::error!(target: "bruk::storage", "db.list_projects_failed err={}", err.diagnostic());
                                (Vec::new(), Some(format!("Failed to load projects: {err}")))
                            }
                        }
                    };
                    let preferences = {
                        let span =
                            factory_logging::boot_log::span("boot.store.db_load_preferences");
                        match db.load_preferences() {
                            Ok(Some(prefs)) => {
                                span.finish(format!("found=true demo_mode={}", prefs.demo_mode));
                                prefs
                            }
                            Ok(None) => {
                                span.finish("found=false demo_mode=false");
                                AppPreferences::empty()
                            }
                            Err(err) => {
                                span.finish_error("ok=false");
                                log::error!(target: "bruk::storage", "db.load_preferences_failed err={}", err.diagnostic());
                                if status_message.is_none() {
                                    status_message =
                                        Some(format!("Failed to load preferences: {err}"));
                                }
                                AppPreferences::empty()
                            }
                        }
                    };
                    (
                        Some(Arc::new(Mutex::new(db))),
                        db_path_display,
                        projects,
                        preferences,
                        status_message,
                        None,
                    )
                }
                Err(err) => {
                    log::error!(target: "bruk::storage", "db.open_failed err={}", err.diagnostic());
                    (
                        None,
                        "Unavailable".to_owned(),
                        Vec::new(),
                        AppPreferences::empty(),
                        Some(format!("Could not open SQLite database: {err}")),
                        Some(format!("Database unavailable: {err}")),
                    )
                }
            };

        let demo_mode = persisted_prefs.demo_mode;
        Self::build_for_mode(
            db,
            db_path_display,
            persisted_projects,
            persisted_prefs,
            demo_mode,
            status_message,
            reg_error,
            path_lookup,
            home,
            secret_store,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_for_mode(
        db: Option<Arc<Mutex<ProjectDatabase>>>,
        db_path_display: String,
        persisted_projects: Vec<Project>,
        mut persisted_prefs: AppPreferences,
        demo_mode: bool,
        status_message: Option<String>,
        registration_error: Option<String>,
        path_lookup: PathLookup,
        home: Option<BrukHome>,
        secret_store: Arc<dyn SecretStore>,
    ) -> Self {
        let build_span = factory_logging::boot_log::span("boot.store.build_for_mode");
        let secrets_store_status = {
            let span = factory_logging::boot_log::span("boot.store.secret_store_status");
            let status = secret_store.status();
            let label = match &status {
                StoreStatus::Available => "available",
                StoreStatus::Locked => "locked",
                StoreStatus::Unavailable(_) => "unavailable",
            };
            span.finish(format!("status={label}"));
            status
        };
        let mut db_path_change_pending = None;
        let mut startup_secret_problems: Vec<(String, SecretProblem)> = Vec::new();
        let mut secrets_error = None;

        if !demo_mode
            && let Some(db_arc) = db.as_ref()
            && let Ok(guard) = db_arc.lock().inspect_err(|err| {
                log::error!(target: "bruk::storage", "db.path_check_failed err={err}");
            })
        {
            let checks_span = factory_logging::boot_log::span("boot.store.secrets_startup_checks");
            let path_check_result = {
                let _s = factory_logging::boot_log::span("boot.store.db_path_change_check");
                guard.check_database_path_change()
            };
            match path_check_result {
                Ok(Some((old_path, new_path))) => {
                    db_path_change_pending = Some((old_path.clone(), new_path.clone()));
                    startup_secret_problems.push((
                        "App".to_owned(),
                        SecretProblem {
                            project_id: None,
                            secret_id: None,
                            secret_name: None,
                            manager_id: Some("keychain".to_owned()),
                            reason: format!(
                                "Database moved or cloned ({} → {}). Open Settings › Secrets to confirm whether this database was moved or cloned before Keychain cleanup runs.",
                                display_with_tilde(&old_path),
                                display_with_tilde(&new_path)
                            ),
                            fix: SecretFix::OpenSecretsSettings,
                            blocking: false,
                        },
                    ));
                }
                Ok(None) => {
                    let migration_result = {
                        let _s =
                            factory_logging::boot_log::span("boot.store.migrate_plaintext_secrets");
                        migrate_plaintext_secrets(&guard, secret_store.as_ref(), false, false)
                    };
                    match migration_result {
                        Ok(report) => {
                            if report.has_user_notice() {
                                startup_secret_problems.push((
                                    "App".to_owned(),
                                    SecretProblem {
                                        project_id: None,
                                        secret_id: None,
                                        secret_name: None,
                                        manager_id: Some("keychain".to_owned()),
                                        reason: report.rotation_notice_body(),
                                        fix: SecretFix::OpenSecretsSettings,
                                        blocking: false,
                                    },
                                ));
                            }
                            let reloaded = {
                                let _s = factory_logging::boot_log::span(
                                    "boot.store.reload_preferences",
                                );
                                guard.load_preferences()
                            };
                            if let Ok(Some(reloaded)) = reloaded {
                                persisted_prefs = reloaded;
                            }
                        }
                        Err(err) => {
                            log::error!(target: "bruk::secrets", "secrets.migration.failed err={}", err.diagnostic());
                            let msg = format!("Plaintext secrets migration paused: {err}");
                            secrets_error = Some(msg.clone());
                            startup_secret_problems.push((
                                "App".to_owned(),
                                SecretProblem {
                                    project_id: None,
                                    secret_id: None,
                                    secret_name: None,
                                    manager_id: Some("keychain".to_owned()),
                                    reason: msg,
                                    fix: SecretFix::OpenSecretsSettings,
                                    blocking: true,
                                },
                            ));
                        }
                    }
                    // Secret tombstone sweeping is deferred to `sweep_secret_tombstones_async`
                    // so Keychain I/O does not block GUI boot.
                }
                Err(err) => {
                    log::error!(target: "bruk::storage", "db.path_check_failed err={}", err.diagnostic());
                    secrets_error = Some(format!("Database path check failed: {err}"));
                }
            }

            // Secrets saved as "MCP servers only" are no longer delivered: say so, once.
            match take_mcp_only_secrets_for_notice(&guard) {
                Ok(secrets) if !secrets.is_empty() => {
                    log::info!(
                        target: "bruk::secrets",
                        "secrets.mcp_only_notice count={}",
                        secrets.len()
                    );
                    let project_name = |id: ProjectId| {
                        persisted_projects
                            .iter()
                            .find(|p| p.id == id)
                            .map(|p| p.name.clone())
                    };
                    startup_secret_problems.push((
                        "App".to_owned(),
                        SecretProblem {
                            project_id: None,
                            secret_id: None,
                            secret_name: None,
                            manager_id: None,
                            reason: mcp_only_secrets_notice_body(&secrets, project_name),
                            fix: SecretFix::OpenSecretsSettings,
                            blocking: false,
                        },
                    ));
                }
                Ok(_) => {}
                Err(err) => {
                    log::warn!(
                        target: "bruk::secrets",
                        "secrets.mcp_only_notice_failed err={}", err.diagnostic()
                    );
                }
            }

            checks_span.finish(format!("path_changed={}", db_path_change_pending.is_some()));
        }
        let (preferences, saved_real_preferences) = if demo_mode {
            let mut real_copy = persisted_prefs.clone();
            real_copy.demo_mode = false;
            let mut sample = AppPreferences::sample();
            sample.demo_mode = true;
            sample.general = persisted_prefs.general;
            sample.appearance = persisted_prefs.appearance;
            sample.machines = persisted_prefs.machines;
            sample.advanced = persisted_prefs.advanced;
            (sample, Some(real_copy))
        } else {
            // The agents' modules are checked on background threads after mount
            // (`check_agents_async`), so the first GUI frame doesn't wait for them.
            let mut clean = persisted_prefs;
            clean.demo_mode = false;
            (clean, None)
        };

        let selected_provider_id = default_selected_provider_id(&preferences);
        let active_view = landing_to_active_view(preferences.general.default_landing_view);

        let using_sample_projects = demo_mode && persisted_projects.is_empty();
        let projects = if using_sample_projects {
            DashboardDataset::sample_projects()
        } else {
            persisted_projects
        };

        let factory = FactoryState::with_projects(projects);
        let selected_project = factory.projects().first().map(|project| project.id);
        let mut expanded_projects = BTreeSet::new();
        if let Some(pid) = selected_project {
            expanded_projects.insert(pid);
        }

        // Runs held before a step keep the work queue items they are for in progress (BRUK-105).
        let held = if demo_mode || using_sample_projects {
            HeldRuns::default()
        } else {
            HeldRuns::load(db.as_ref())
        };

        let mut work_queues = BTreeMap::new();
        let mut catalogs = BTreeMap::new();
        let mut workflows_overviews = BTreeMap::new();
        let mut project_settings = BTreeMap::new();
        let mut unreadable_settings = BTreeSet::new();
        {
            let projects_span = factory_logging::boot_log::span("boot.store.load_projects_data");
            for project in factory.projects() {
                let path_str = project.root_path.display().to_string();
                if demo_mode {
                    let settings = ProjectSettings::for_project(
                        &project.name,
                        &path_str,
                        &project.default_branch,
                    );
                    let mut queue = ProjectWorkQueue::for_project(&project.name);
                    queue.intakes = settings.intakes.clone();
                    work_queues.insert(project.name.clone(), queue);
                    workflows_overviews.insert(
                        project.name.clone(),
                        ProjectWorkflowsOverview::for_project(&project.name),
                    );
                    project_settings.insert(project.name.clone(), settings);
                } else {
                    let project_span = factory_logging::boot_log::span("boot.store.project_load");
                    let t_settings = std::time::Instant::now();
                    let loaded_settings = db.as_ref().and_then(|db| {
                        read_db(db, |db| db.load_project_settings(project.id)).unwrap_or_else(|err| {
                            log::error!(target: "bruk::storage", "db.load_project_settings_failed project_id={} err={err}", project.id);
                            unreadable_settings.insert(project.id);
                            None
                        })
                    });
                    let mut settings = loaded_settings.unwrap_or_else(|| {
                        ProjectSettings::empty(&project.name, &path_str, &project.default_branch)
                    });
                    let settings_ms = t_settings.elapsed().as_secs_f64() * 1000.0;

                    let t_git = std::time::Instant::now();
                    let mut probed_git = false;
                    if (settings.git_remote.trim().is_empty()
                        || settings.github_repo.trim().is_empty())
                        && {
                            probed_git = true;
                            true
                        }
                        && let Some(detected) = detect_git_remote_info(&project.root_path)
                    {
                        let before_repo = settings.github_repo.clone();
                        let before_remote = settings.git_remote.clone();
                        settings.apply_detected_git_remote(&detected);
                        if !unreadable_settings.contains(&project.id)
                            && (settings.github_repo != before_repo
                                || settings.git_remote != before_remote)
                            && let Some(db_arc) = db.as_ref()
                            && let Ok(guard) = db_arc.lock()
                            && let Err(err) = guard.save_project_settings(project.id, &settings)
                        {
                            log::error!(
                                target: "bruk::storage",
                                "db.save_project_settings_failed project_id={} project={:?} err={}",
                                project.id,
                                project.name,
                                err.diagnostic()
                            );
                        }
                    }
                    let git_remote_ms = t_git.elapsed().as_secs_f64() * 1000.0;

                    let t_catalog = std::time::Instant::now();
                    // The module host for this folder starts once it's loaded, and reads the
                    // catalogs again with its modules' definitions when they have some.
                    let catalog = BrukCatalog::load_for_project(&project.root_path);
                    sync_project_workflows_from_catalog(&mut settings, &catalog);
                    let catalog_ms = t_catalog.elapsed().as_secs_f64() * 1000.0;

                    let t_queue = std::time::Instant::now();
                    let (loaded_queue, next_in_database) = db
                        .as_ref()
                        .and_then(|db| db.lock().inspect_err(|err| {
                            log::error!(target: "bruk::storage", "db.load_project_work_queue_failed project_id={} run_number=1 err={err}", project.id);
                        }).ok())
                        .map(|guard| {
                            let queue = guard.load_project_work_queue(project.id).unwrap_or_else(|err| {
                                log::error!(target: "bruk::storage", "db.load_project_work_queue_failed project_id={} err={}", project.id, err.diagnostic());
                                None
                            });
                            let next = guard.next_run_number_for_project(project.id).unwrap_or_else(|err| {
                                log::error!(target: "bruk::storage", "db.next_run_number_for_project_failed project_id={} fallback=1 err={}", project.id, err.diagnostic());
                                1
                            });
                            (queue, next)
                        })
                        .unwrap_or((None, 1));
                    let mut queue =
                        loaded_queue.unwrap_or_else(|| ProjectWorkQueue::empty(&project.name));
                    queue.forget_ad_hoc_runs();
                    // The runs the project has had, wherever they were started from, are the
                    // ones the database numbered and any still going.
                    queue.next_run_number = runner_registry()
                        .lock()
                        .map_or(next_in_database.max(1), |reg| {
                            reg.next_run_number(&project.root_path, next_in_database)
                        });
                    // Items left In progress by a run that isn't going any more (Bruk quit during
                    // it) go back to Ready for agents instead of holding a slot forever.
                    let mut running: BTreeSet<_> = runner_registry()
                        .lock()
                        .map(|reg| {
                            reg.queue_items
                                .values()
                                .filter(|item| item.in_project(db.as_ref(), &project.name))
                                .map(|item| item.work_key.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    running.extend(held.queue_issues(&project.name, &queue));
                    for interrupted in held
                        .interrupted
                        .values()
                        .filter(|r| r.saved.project_id == project.id)
                    {
                        let saved = &interrupted.saved;
                        if let Some(key) = &saved.work_key
                            && queue.mark_item_run_held(key, saved.run_number, "Interrupted")
                        {
                            running.insert(key.clone());
                        }
                    }
                    // Do not release ownership on an unreadable recovery index.
                    if !held.recovery_read_failed {
                        queue.requeue_interrupted_runs(|issue| running.contains(issue));
                    }
                    apply_project_settings_to_queue(&settings, &mut queue);
                    let queue_ms = t_queue.elapsed().as_secs_f64() * 1000.0;

                    work_queues.insert(project.name.clone(), queue);
                    workflows_overviews.insert(
                        project.name.clone(),
                        ProjectWorkflowsOverview::from_catalog(&project.name, &catalog),
                    );
                    catalogs.insert(project.name.clone(), catalog);
                    project_settings.insert(project.name.clone(), settings);
                    project_span.finish(format!(
                        "project_id={} settings_ms={settings_ms:.1} git_remote_ms={git_remote_ms:.1} git_probed={probed_git} catalog_ms={catalog_ms:.1} queue_ms={queue_ms:.1}",
                        project.id
                    ));
                }
            }
            projects_span.finish(format!(
                "projects={} demo_mode={demo_mode}",
                factory.projects().len()
            ));
        }

        let work_queue_selected_issue = selected_project
            .and_then(|pid| factory.project(pid))
            .and_then(|project| work_queues.get(&project.name))
            .and_then(ProjectWorkQueue::default_selected_issue);
        let workflows_selected_id = selected_project
            .and_then(|pid| factory.project(pid))
            .and_then(|project| workflows_overviews.get(&project.name))
            .and_then(ProjectWorkflowsOverview::default_selected_id);

        let mut workflow_run_slots = BTreeMap::new();
        let (
            dashboard_dataset,
            inbox,
            machines_fleet,
            workflow_runs_detail,
            active_workflow_run_key,
            workflow_run_selected_step,
            active_workflow_editor_key,
        ) = if demo_mode {
            let mut runs_detail = BTreeMap::new();
            let default_run = WorkflowRunViewData::sample_release_prep();
            let default_step = default_run.active_step_index;
            runs_detail.insert(
                ("api-gateway".to_owned(), "Release prep".to_owned()),
                default_run,
            );
            (
                DashboardDataset::sample(),
                InboxState::sample(),
                MachinesFleet::sample(),
                runs_detail,
                ("api-gateway".to_owned(), "Release prep".to_owned()),
                default_step,
                ("api-gateway".to_owned(), "fix-issue".to_owned()),
            )
        } else {
            let persisted_runs = {
                let span = factory_logging::boot_log::span("boot.store.load_workflow_runs");
                let runs = db
                    .as_ref()
                    .and_then(|db| read_db(db, ProjectDatabase::list_all_workflow_runs)
                        .inspect_err(|err| log::error!(target: "bruk::storage", "db.list_all_workflow_runs_failed err={err}")).ok())
                    .unwrap_or_default();
                span.finish(format!("count={}", runs.len()));
                runs
            };
            let chat_usage = {
                let span = factory_logging::boot_log::span("boot.store.load_chat_usage");
                // Whether each chat is still there is read from its saved row.
                crate::chats::saves::flush();
                let usage = db
                    .as_ref()
                    .and_then(|db| read_db(db, ProjectDatabase::list_chat_usage_records)
                        .inspect_err(|err| log::error!(target: "bruk::storage", "db.list_chat_usage_records_failed err={err}")).ok())
                    .unwrap_or_default();
                span.finish(format!("count={}", usage.len()));
                usage
            };
            let dashboard = {
                let _span = factory_logging::boot_log::span("boot.store.build_dashboard_dataset");
                let summaries: Vec<WorkflowRunSummary> = persisted_runs
                    .iter()
                    .map(PersistedWorkflowRun::to_summary)
                    .collect();
                DashboardDataset::from_usage(&summaries, &chat_usage)
            };
            let mut runs_detail = BTreeMap::new();
            let mut active_key = (String::new(), String::new());
            for run in &persisted_runs {
                let key = (run.project_name.clone(), run.workflow_name.clone());
                if active_key.0.is_empty() {
                    active_key = key.clone();
                }
                // Capture the same persisted run's ID as its view, so an
                // export on restart never guesses from a name or number.
                workflow_run_slots
                    .entry(key.clone())
                    .or_insert_with(|| run.id.clone());
                runs_detail.entry(key).or_insert_with(|| {
                    let mut view = run.view.clone();
                    view.work_key = run.work_key.clone();
                    view
                });
                if let Some(overview) = workflows_overviews.get_mut(&run.project_name)
                    && let Some(entry) = overview.workflow_mut(&run.workflow_id)
                {
                    let dot = RunOutcomeDot::of(run.status);
                    if entry.last_ten_runs.len() >= 10 {
                        entry.last_ten_runs.remove(0);
                    }
                    entry.last_ten_runs.push(dot);
                    entry.last_run_caption = format!("Run #{}", run.run_number);
                    entry.last_run_order = entry.last_run_order.min(run.run_number);
                    if entry.recent_runs.len() < 5 {
                        entry.recent_runs.push(WorkflowRecentRun {
                            run_id: run.id.clone(),
                            run_number: run.run_number,
                            summary: run.summary.clone(),
                            status: RecentRunStatus::of(run.status),
                        });
                    }
                }
            }
            (
                dashboard,
                InboxState::empty(),
                MachinesFleet::empty(),
                runs_detail,
                active_key,
                0,
                (String::new(), String::new()),
            )
        };

        let chat_sessions = if using_sample_projects {
            BTreeMap::new()
        } else {
            let span = factory_logging::boot_log::span("boot.store.load_chat_sessions");
            let sessions = load_chat_sessions(db.as_ref());
            span.finish(format!("count={}", sessions.len()));
            sessions
        };

        let (secrets, secrets_snapshot) = if demo_mode {
            (Vec::new(), SecretsMetadataSnapshot::default())
        } else if let Some(db_arc) = db.as_ref()
            && let Ok(guard) = db_arc.lock().inspect_err(|err| {
                log::warn!(target: "bruk::secrets", "secrets.snapshot_refresh_failed err={err}");
            })
        {
            let span = factory_logging::boot_log::span("boot.store.load_secrets_metadata");
            let (records, snapshot) = crate::secrets::read_metadata(&guard, &preferences);
            let records = records.unwrap_or_default();
            span.finish(format!("count={}", records.len()));
            (records, snapshot.unwrap_or_default())
        } else {
            (Vec::new(), SecretsMetadataSnapshot::default())
        };
        // What it reads stays removed from what modules say until Bruk quits, whichever folder
        // read it.
        let secret_resolver = Arc::new(
            SecretResolver::new(Arc::clone(&secret_store), secrets_snapshot)
                .with_handled_secrets(crate::secrets::handled_secrets()),
        );

        let inbox_selected_id = inbox.default_selected_id();
        let (inbox_edited_command, inbox_always_allow_pattern, inbox_question_choice) =
            draft_defaults_for_selection(&inbox, inbox_selected_id.as_deref());
        let selected_machine_id = machines_fleet.default_selected_id();

        let mut app = Self {
            core: Core {
                pause: crate::pause::ProfilePause::load(db.as_ref()),
                factory,
                db,
                db_path_display,
                home,
                demo_mode,
                using_sample_projects,
                saved_real_preferences,
                path_lookup,
                selected_project,
                preferences,
                unchecked_sign_outs: BTreeSet::new(),
            },
            shell: Shell {
                home_setup: None,
                active_view,
                expanded_projects,
                menubar_popover_open: false,
                menubar_anchor_bounds: None,
                sidebar_visible: true,
                status_message,
            },
            forms: ProjectForms {
                clone_source_input: String::new(),
                clone_name_input: String::new(),
                clone_in_progress: false,
                create_name_input: String::new(),
                create_location_input: String::new(),
                create_branch_input: "main".to_owned(),
                create_readme: true,
                create_in_progress: false,
                registration_error,
            },
            workspace: Workspace::default(),
            runs_overview: RunsOverview::default(),
            run_views: RunViews {
                workflow_runs_detail,
                active_workflow_run_key,
                workflow_run_slots,
                background_run_views: BTreeMap::new(),
                workflow_run_selected_step,
                workflow_run_tab: RunDetailTab::Output,
                workflow_run_inspector_visible: true,
                run_start_gates: BTreeMap::new(),
            },
            chats: Chats {
                chat_sessions,
                chat_selected: BTreeMap::new(),
                chat_new_provider: None,
                chat_new_account: None,
                chat_new_agent: None,
                chat_new_model: None,
                chat_new_effort: None,
                chat_new_sandbox: None,
                chat_new_workspace: None,
                chat_pending_attachments: Vec::new(),
                chat_refused_send: None,
                chat_context_open: false,
                chat_changes_open: false,
                chat_git_status: BTreeMap::new(),
                chat_git_loading: BTreeSet::new(),
                chat_git_refresh_pending: BTreeSet::new(),
                chat_git_busy: BTreeSet::new(),
                chat_git_errors: BTreeMap::new(),
                chat_git_feedback: BTreeMap::new(),
                worktree_prune_projects: BTreeSet::new(),
                chats_pruning: BTreeSet::new(),
                deleted_chat_turns: BTreeMap::new(),
                chat_secrets_caches: BTreeMap::new(),
            },
            queues: Queues {
                work_queues,
                work_queue_view_mode: WorkQueueViewMode::Board,
                work_queue_selected_issue,
                work_queue_inspector_visible: true,
                work_queue_unmatched_expanded: false,
                syncing: BTreeSet::new(),
            },
            dashboard: Dashboard {
                dashboard_dataset,
                dashboard_granularity: DashboardGranularity::Week,
                dashboard_period_offset: 0,
                dashboard_project_filter: None,
                tokens_show_table: false,
            },
            inbox: Inbox {
                inbox,
                inbox_filter: InboxFilter::All,
                inbox_selected_id,
                inbox_answered_expanded: false,
                inbox_waiting_rules_open: false,
                inbox_editing_command: false,
                inbox_edited_command,
                inbox_always_allow_open: false,
                inbox_always_allow_pattern,
                inbox_note_draft: String::new(),
                inbox_question_choice,
                conversation_drafts: Default::default(),
                sending_answers: Default::default(),
                inbox_feedback: None,
            },
            machines: MachinesPage {
                machines_fleet,
                selected_machine_id,
                machines_changes_expanded: false,
                machines_update_cores_open: false,
                machines_add_drawer_open: false,
                machines_settings_open: false,
            },
            prefs_window: PreferencesWindow {
                preferences_open: false,
                preferences_focused: false,
                preferences_tab: PreferencesTab::Providers,
                selected_provider_id,
                selected_prefs_machine_id: selected_machine_id,
                preferences_feedback: None,
                preferences_error: None,
            },
            settings: ProjectSettingsState {
                project_settings,
                unreadable_settings,
                project_settings_tab: ProjectSettingsTab::IssuesAndIntake,
                project_settings_feedback: None,
                project_settings_error: None,
                mcp_server_errors: BTreeMap::new(),
            },
            workflows: Workflows {
                catalogs,
                catalog_reads: Default::default(),
                workflows_overviews,
                workflows_filter: WorkflowsFilter::All,
                workflows_sort: WorkflowsSort::LastRun,
                workflows_search: String::new(),
                workflows_selected_id,
                workflows_inspector_visible: true,
                workflows_new_drawer_open: false,
                workflows_run_open: false,
            },
            editors: WorkflowEditors {
                active_workflow_editor_key,
                workflow_editor_return_view: ActiveView::Workflows,

                workflow_editor_inspector_visible: true,

                workflow_editor_run_open: false,
            },
            secrets: Secrets {
                secret_store,
                secret_resolver,
                secrets,
                secrets_store_status,
                db_path_change_pending,
                secrets_feedback: None,
                secrets_error,
                keychain_saves: BTreeSet::new(),
                secrets_prefill_name: None,
                secrets_prefill_scope: None,
            },
            held,
        };
        app.inbox.file_agents_moved_notice(&app.core);
        file_held_run_items(
            &mut app.inbox,
            &app.held,
            app.core
                .db
                .as_ref()
                .and_then(|db| db.lock().ok())
                .as_deref(),
        );
        app.workspace
            .follow_selected_project(&app.core, &app.run_views, &app.held);
        for (project_name, problem) in startup_secret_problems {
            let _ = app.inbox.file_secret_problem(
                McpProblemContext {
                    project_name: &project_name,
                    context_label: "Secrets".to_owned(),
                    where_label: "Startup check".to_owned(),
                    run_number: 0,
                    provider: default_provider(),
                },
                &problem,
            );
        }
        build_span.finish(format!(
            "demo_mode={demo_mode} projects={}",
            app.core.factory.projects().len()
        ));
        app
    }
}
