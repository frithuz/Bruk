//! Discovering work for each project source and enabled intake kind, and
//! the label that marks an issue an agent is working on.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use factory_github::{AGENT_WORKING_LABEL, ClosedTurns, KnownWork, work_queue::IntakeDiff};
use factory_module_api::{
    CancelToken,
    issues::{Issue, IssueFilterClause, IssueList, WorkTarget},
};
use factory_modules::{HOST_START_LIMIT, HostError, ModuleHostSlot};
use factory_types::intake::IntakeListing;
use factory_types::{ProjectIntake, ProjectSourceId, WorkKey, WorkKind, current_unix_seconds};
use nsh_core::prelude::*;

use crate::events::{AppEvent, publish};
use crate::host::module_host_slot;
use crate::issue_sources::{host_error, issue_project, issue_source_unavailable, run_issue_source};
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::{apply_project_settings_to_queue, project_settings};
use crate::shell::shell;
use crate::state::core;
use crate::work_queue::checks::note_sync_ended;
use crate::work_queue::{queues, start_queue_item_run};

/// Waits for the module host in `slot`, then runs `work` with it: the answer, or why there is no
/// host. For a worker thread, which takes this Bruk's slot from the UI thread.
fn with_host<T>(
    slot: &ModuleHostSlot,
    work: impl FnOnce(&factory_modules::ModuleHost) -> Result<T, HostError>,
) -> Result<T, String> {
    let host = slot
        .wait(HOST_START_LIMIT, &|| false)
        .map_err(|err| err.to_string())?;
    work(&host).map_err(|err| host_error(&err))
}

struct WorkingLabelUpdate {
    source: factory_runner_api::RunIssueSource,
    target: WorkTarget,
    add_labels: Vec<String>,
    remove_labels: Vec<String>,
}

fn working_label_update(
    core: &crate::state::Core,
    settings: &factory_config::ProjectSettings,
    key: &WorkKey,
    add: bool,
) -> Option<WorkingLabelUpdate> {
    let source = &settings.sources.get(&key.source_id)?.settings;
    if core.demo_mode || !source.connected || !source.add_working_label {
        return None;
    }
    let label = vec![AGENT_WORKING_LABEL.to_owned()];
    let (add_labels, remove_labels) = if add {
        (label, Vec::new())
    } else {
        (Vec::new(), label)
    };
    Some(WorkingLabelUpdate {
        source: run_issue_source(core, settings, key)?,
        target: key.target(),
        add_labels,
        remove_labels,
    })
}

/// Adds the working label to issue `key` of project `project_name`, or removes it,
/// through the project's issue source, when the project asks for the label. The project is the
/// run's or the item's own, not whichever project is selected.
pub(crate) fn spawn_working_label_update(project_name: &str, key: &WorkKey, add: bool) {
    let job = core().with_untracked(|core| {
        project_settings().with_untracked(|settings_state| {
            let settings = settings_state.project_settings.get(project_name)?;
            working_label_update(core, settings, key, add)
        })
    });

    let Some(WorkingLabelUpdate {
        source,
        target,
        add_labels,
        remove_labels,
    }) = job
    else {
        return;
    };
    let work_key = key.clone();
    let issue = queues().with_untracked(|queues| {
        queues.work_queues.get(project_name).map_or_else(
            || format!("#{}", key.number),
            |queue| queue.work_reference(key),
        )
    });
    let slot = module_host_slot();
    let project_name = project_name.to_owned();
    run_in_background(
        "updating an issue's working label",
        move || {
            with_host(&slot, |host| {
                host.update_issue_labels(
                    &source.id,
                    &source.project,
                    target,
                    &add_labels,
                    &remove_labels,
                    &CancelToken::new(),
                )
            })
        },
        move |result| {
            working_label_updated(
                &project_name,
                work_key,
                &issue,
                add,
                flatten_worker_result(result),
            );
        },
    );
}

/// The call to project `project_name`'s issue source that added the working label to issue
/// `work_key` (`issue`, as the project refers to it) or removed it returned `result`: it
/// says so to this Bruk's subscribers ([`AppEvent::IssueLabelChanged`]), or why it didn't on the
/// status line. On the UI thread.
pub(crate) fn working_label_updated(
    project_name: &str,
    work_key: WorkKey,
    issue: &str,
    add: bool,
    result: Result<(), String>,
) {
    match result {
        Ok(()) => publish(AppEvent::IssueLabelChanged {
            project: project_name.to_owned(),
            work_key,
            label: AGENT_WORKING_LABEL.to_owned(),
            added: add,
        }),
        Err(err) => {
            log::warn!(target: "bruk::work_queue",
                "work_queue.label.failed project={project_name:?} source={} kind={} number={} add={add} err=working_label_update",
                work_key.source_id.as_str().escape_debug(), work_key.kind.as_str(), work_key.number);
            let verb = if add { "add" } else { "remove" };
            shell().update(|shell| {
                shell.status_message = Some(format!(
                    "Could not {verb} '{AGENT_WORKING_LABEL}' label on {issue}: {err}"
                ));
            });
        }
    }
}

/// Stable even if the project picker changes while a worker is running.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SyncKey {
    pub(crate) project: String,
    pub(crate) source: ProjectSourceId,
}

impl SyncKey {
    pub(crate) fn new(project: &str, source: &ProjectSourceId) -> Self {
        Self {
            project: project.to_owned(),
            source: source.clone(),
        }
    }
}

pub fn sync_work_queue() {
    let project = core().with_untracked(|core| core.selected_project_name());
    sync_project_issues(&project);
}

/// *Test & Sync* only tests the connection shown in the settings card.
pub fn test_and_sync_project_issue_source(source: &ProjectSourceId) {
    let project = core().with_untracked(|core| core.selected_project_name());
    sync_source(SyncKey::new(&project, source), SyncKind::TestAndSync);
}

/// How a sync of a project's issues was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncKind {
    /// Sync, on the Work Queue, in the menu or the command palette, or after held issues were
    /// resumed: the status line says how it went.
    Sync,
    /// *Test & Sync* under Project Settings › Issues & intake: the source checks its settings
    /// first, and the page says how it went too.
    TestAndSync,
    /// A check Bruk makes by itself (BRUK-141): only the project's settings and Work Queue show
    /// what it found.
    Check,
}

/// Launch independent workers, including for a manual sync after resuming work.
pub(crate) fn sync_project_issues(project_name: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    for job in prepare_project_sync(project_name) {
        launch_sync(job);
    }
}

fn prepare_project_sync(project_name: &str) -> Vec<SyncJob> {
    let (settings, demo) = core().with_untracked(|core| {
        project_settings().with_untracked(|state| {
            (
                state
                    .project_settings
                    .get(project_name)
                    .cloned()
                    .or_else(|| {
                        (core.selected_project_name() == project_name)
                            .then(|| state.active_project_settings_clone(core))
                    }),
                core.demo_mode,
            )
        })
    });
    let Some(settings) = settings else {
        return Vec::new();
    };
    let targets: Vec<_> = settings
        .sources
        .iter()
        .filter(|source| {
            demo || settings
                .intakes
                .iter()
                .any(|row| row.enabled && row.source_id == source.id)
        })
        .take(if demo { 1 } else { usize::MAX })
        .collect();
    if targets.is_empty() {
        let message = if settings.sources.first().is_some() {
            "Enable an intake before syncing."
        } else {
            "Configure a source before syncing."
        };
        shell().update(|shell| shell.status_message = Some(message.to_owned()));
        return Vec::new();
    }
    let mut jobs = Vec::new();
    let report = SyncReport::default();
    for source in &targets {
        let key = SyncKey::new(project_name, &source.id);
        let job = prepare_sync(key.clone(), SyncKind::Sync);
        if targets.len() > 1 {
            let status = match &job {
                Some(job) => format!("{} syncing", job.source_name),
                None if queues().with_untracked(|q| q.syncing.contains(&key)) => {
                    format!("{} already syncing", source.module_source_id)
                }
                None => {
                    let id = &source.module_source_id;
                    crate::host::module_host()
                        .and_then(|host| {
                            let module = host.module_for_issue_source(id)?;
                            let name = &module.manifest.name;
                            if crate::issue_sources::native_source_failed(&host, &module) {
                                Some(format!("{name} failed"))
                            } else {
                                (!module.enabled).then(|| format!("{name} turned off"))
                            }
                        })
                        .unwrap_or_else(|| format!("{id} failed"))
                }
            };
            report.0.borrow_mut().push((source.id.clone(), status));
        }
        if let Some(mut job) = job {
            if targets.len() > 1 {
                job.report = Some(report.clone());
            }
            jobs.push(job);
        }
    }
    if targets.len() > 1 {
        report.show();
    }
    jobs
}

/// One manual sync's results in project order, shared only by its UI callbacks.
/// A check or another project's sync cannot contribute to this report.
#[derive(Clone, Default)]
struct SyncReport(Rc<RefCell<Vec<(ProjectSourceId, String)>>>);

impl SyncReport {
    fn finish(&self, source: &ProjectSourceId, message: String) {
        if let Some((_, status)) = self.0.borrow_mut().iter_mut().find(|(id, _)| id == source) {
            *status = message;
        }
        self.show();
    }

    fn show(&self) {
        let results = self.0.borrow();
        let summary = results
            .iter()
            .map(|(_, status)| status.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        shell().update(|shell| shell.status_message = Some(summary));
    }
}

pub(crate) fn sync_source(key: SyncKey, kind: SyncKind) {
    if crate::pause::refuse_start() {
        return;
    }
    if let Some(job) = prepare_sync(key, kind) {
        launch_sync(job);
    }
}

struct SyncJob {
    report: Option<SyncReport>,
    key: SyncKey,
    kind: SyncKind,
    source: String,
    source_name: String,
    /// The module the source comes from, whose pane can hold settings the source uses.
    module: Option<String>,
    project: factory_module_api::issues::IssueProject,
    listings: Vec<Listing>,
    known: KnownWork,
}

#[derive(Debug, PartialEq, Eq)]
struct Listing {
    kind: WorkKind,
    rows: Vec<ProjectIntake>,
}

impl Listing {
    fn for_source(intakes: &factory_types::ProjectIntakes, source: &ProjectSourceId) -> Vec<Self> {
        [WorkKind::Issue, WorkKind::PullRequest]
            .into_iter()
            .filter(|&kind| intakes.discovers(source, kind))
            .map(|kind| Self {
                kind,
                rows: intakes
                    .iter()
                    .filter(|row| row.enabled && &row.source_id == source && row.kind == kind)
                    // A run ending during sync cannot invalidate the search.
                    // Apply the live suspension when deciding what may start.
                    .map(|row| ProjectIntake {
                        failure_streak: 0,
                        suspended: false,
                        ..row.for_routing()
                    })
                    .collect(),
            })
            .collect()
    }
}

/// Reserve this source on the UI thread before starting its worker.
fn prepare_sync(key: SyncKey, kind: SyncKind) -> Option<SyncJob> {
    let project_name = key.project.as_str();
    let from_settings = kind == SyncKind::TestAndSync;
    let quiet = kind == SyncKind::Check;
    let mut background_job: Option<SyncJob> = None;

    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    project_settings().update(|settings_state| {
                        let fail = |shell: &mut crate::shell::Shell,
                                    settings_state: &mut crate::project_settings::ProjectSettingsState,
                                    reason: &str, msg: String| {
                            log::info!(target: "bruk::work_queue",
                                "work_queue.sync.skipped project={project_name:?} source={} mode={kind:?} reason={reason}",
                                key.source.as_str().escape_debug());
                            if quiet {
                                // It's tried again at the next check, not at once.
                                note_sync_ended(&key);
                                return;
                            }
                            shell.status_message = Some(msg.clone());
                            if from_settings {
                                settings_state.project_settings_feedback = None;
                                settings_state.project_settings_error = Some(msg);
                            }
                        };
                        if core.demo_mode {
                            if quiet {
                                return;
                            }
                            let queue = queues.ensure_queue_mut(core, project_name);
                            let slug = queue.repo_slug.clone();
                            let msg = match queue.sync_issues() {
                                Some(imported) => {
                                    queues.work_queue_selected_issue = Some(imported.work_key.clone());
                                    format!(
                                        "Synced {slug} — queued {} {}",
                                        imported.reference(),
                                        imported.title
                                    )
                                }
                                None => format!("Synced {slug} — work queue is up to date"),
                            };
                            shell.status_message = Some(msg.clone());
                            if from_settings {
                                settings_state.project_settings_error = None;
                                settings_state.project_settings_feedback = Some(msg);
                            }
                            return;
                        }

                        if queues.syncing.contains(&key) {
                            return;
                        }

                        let settings = match settings_state.project_settings.get(project_name) {
                            Some(settings) if settings.archived => return,
                            Some(settings) => settings.clone(),
                            None if !quiet && core.selected_project_name() == project_name => {
                                settings_state.active_project_settings_clone(core)
                            }
                            None => return,
                        };
                        if settings.project_name.trim().is_empty() {
                            fail(
                                shell,
                                settings_state,
                                "no_project",
                                "Select or register a project before syncing issues.".to_owned(),
                            );
                            return;
                        }

                        let Some(connection) = settings.sources.get(&key.source) else {
                            fail(shell, settings_state, "no_source", "Configure a source before syncing.".to_owned());
                            return;
                        };
                        let listings = Listing::for_source(&settings.intakes, &connection.id);
                        if listings.is_empty() && !from_settings {
                            return;
                        }
                        let source = connection.module_source_id.clone();
                        let module_source = factory_types::IssueSourceKind::Module(source.clone());
                        if let Some(why) = issue_source_unavailable(&module_source) {
                            if let Some(source) = settings_state.project_settings.get_mut(project_name)
                                .and_then(|settings| settings.sources.settings_mut(&key.source))
                            {
                                source.apply_sync_error(&why);
                                settings_state.persist_project_settings_by_name(core, project_name);
                            }
                            if let Some(queue) = queues.work_queues.get_mut(project_name) {
                                queue.begin_source_sync(&key.source);
                                crate::dashboard::sync_merges(core, project_name, queue);
                                queues.persist_work_queue_by_name(core, project_name);
                            }
                            fail(shell, settings_state, "source_unavailable", why);
                            return;
                        }
                        let info = crate::issue_sources::issue_sources_untracked()
                            .into_iter()
                            .find(|info| info.descriptor.id.as_str() == source);
                        let module = info
                            .as_ref()
                            .map(|info| info.module_id.as_str().to_owned());
                        let source_name =
                            info.map_or_else(|| source.clone(), |info| info.descriptor.name);
                        let Some(project) = issue_project(core, &settings) else {
                            fail(
                                shell,
                                settings_state,
                                "project_unregistered",
                                "Register the project before syncing its issues.".to_owned(),
                            );
                            return;
                        };

                        queues.syncing.insert(key.clone());
                        if !quiet {
                            settings_state.project_settings_error = None;
                            let syncing_msg =
                                format!("Syncing {source_name} for {}…", settings.project_name);
                            shell.status_message = Some(syncing_msg.clone());
                            if from_settings {
                                settings_state.project_settings_feedback = Some(syncing_msg);
                            }
                        }

                        let known = queues.work_queues.get_mut(project_name)
                            .map(|queue| queue.begin_source_sync(&key.source))
                            .unwrap_or_default();
                        background_job = Some(SyncJob {
                            report: None,
                            known,
                            listings,
                            key: key.clone(),
                            kind,
                            source,
                            source_name,
                            module,
                            project,
                        });
                    })
                })
            })
        })
    });

    background_job
}

struct VerifiedListing {
    listing: IntakeListing,
    errors: Vec<String>,
    /// The older closed work it looked up.
    closed: ClosedTurns,
}

type ListingResult = (Listing, Result<VerifiedListing, String>);

impl Listing {
    fn read(
        &self,
        known: impl Into<KnownWork>,
        fetch: impl FnMut(&[IssueFilterClause]) -> Result<IssueList, String>,
        mut lookup: impl FnMut(WorkTarget) -> Result<Option<Issue>, String>,
    ) -> Result<VerifiedListing, String> {
        let known = known.into();
        let always: BTreeSet<_> = known.always(&self.rows[0].source_id, self.kind).collect();
        let mut closed = known.closed(self.kind);
        let numbers: Vec<_> = always.iter().chain(closed.numbers()).copied().collect();
        let mut errors = Vec::new();
        let listing =
            IntakeListing::read_with_known(&self.rows, fetch, numbers.into_iter(), |number| {
                // Only work the list left out gets here, so listed work takes no turn.
                if !always.contains(&number) && !closed.take(number) {
                    return None;
                }
                let target = WorkTarget {
                    kind: self.kind,
                    number,
                };
                match lookup(target) {
                    Ok(item) => item,
                    Err(error) => {
                        closed.fail(number);
                        errors.push(format!(
                            "Could not verify {} #{number} — {error}",
                            self.kind.as_str()
                        ));
                        None
                    }
                }
            })?;
        Ok(VerifiedListing {
            listing,
            errors,
            closed,
        })
    }
}

struct SyncOutcome {
    diffs: Vec<(WorkKind, IntakeDiff)>,
    updated: bool,
    result: Result<String, String>,
}

/// Keep successful lists even if another kind failed. A disabled intake or a
/// changed search makes only that pair's in-flight response obsolete.
fn apply_listings<'a>(
    results: Result<Vec<ListingResult>, String>,
    settings: &mut factory_config::ProjectSettings,
    source_id: &ProjectSourceId,
    source_name: &str,
    busy: &BTreeSet<WorkKey>,
    queue: impl FnOnce() -> &'a mut factory_github::ProjectWorkQueue,
) -> Option<SyncOutcome> {
    let current = Listing::for_source(&settings.intakes, source_id);
    let mut errors = Vec::new();
    let mut summaries = Vec::new();
    let mut diffs = Vec::new();

    let now = current_unix_seconds();
    match results {
        Err(message) => errors.push(message),
        Ok(results) if results.is_empty() => {
            settings
                .sources
                .settings_mut(source_id)?
                .apply_verification_success(now);
            return Some(SyncOutcome {
                diffs,
                updated: false,
                result: Ok(format!("Verified {source_name}")),
            });
        }
        Ok(results) => {
            let mut lists = Vec::new();
            for (listing, result) in results {
                if current.contains(&listing) {
                    match result {
                        Ok(mut verified) => {
                            if !verified.errors.is_empty() {
                                verified.listing.list.complete = false;
                            }
                            errors.extend(verified.errors);
                            lists.push((listing.kind, verified.listing, verified.closed));
                        }
                        Err(message) => errors.push(message),
                    }
                }
            }
            if !lists.is_empty() {
                let queue = queue();
                apply_project_settings_to_queue(settings, queue);
                for (kind, list, closed) in lists {
                    let diff = queue.apply_intake_listing_with_runs(
                        source_id,
                        kind,
                        source_name,
                        &list,
                        busy,
                    );
                    queue.finish_closed_checks(source_id, kind, &closed);
                    settings
                        .sources
                        .settings_mut(source_id)?
                        .apply_sync_success(kind, diff.total_open as u32, now);
                    summaries.push(sync_summary(kind, &list.list, &diff));
                    diffs.push((kind, diff));
                }
            }
        }
    }
    if !errors.is_empty() {
        let message = errors.join(" · ");
        settings
            .sources
            .settings_mut(source_id)?
            .apply_sync_error(&message);
        return Some(SyncOutcome {
            diffs,
            updated: !summaries.is_empty(),
            result: Err(message),
        });
    }
    (!summaries.is_empty()).then(|| SyncOutcome {
        diffs,
        updated: true,
        result: Ok(summaries.join(" · ")),
    })
}

/// The system log truncates long lines. Page the lists so a busy project's last
/// item is as traceable as its first. Auto-start can reserve work from other
/// sources too, so only include matching keys in each listing's line.
fn log_intake(
    key: &SyncKey,
    kind: WorkKind,
    diff: &IntakeDiff,
    started: &[WorkKey],
    settings: &factory_config::ProjectSettings,
    slots_busy: usize,
) {
    let auto_started: Vec<_> = started
        .iter()
        .filter(|item| item.source_id == key.source && item.kind == kind)
        .map(|item| item.number)
        .collect();
    const LIMIT: usize = 5;
    let length = [
        diff.queued.len(),
        auto_started.len(),
        diff.unmatched.len(),
        diff.dropped.len(),
        diff.retained.len(),
    ]
    .into_iter()
    .max()
    .unwrap_or_default()
    .max(1);
    fn page<T>(list: &[T], offset: usize) -> &[T] {
        &list[offset.min(list.len())..(offset + LIMIT).min(list.len())]
    }
    for offset in (0..length).step_by(LIMIT) {
        log::info!(target: "bruk::work_queue",
            "work_queue.sync.intake project={:?} source={} kind={} queued={:?} auto_started={:?} unmatched={:?} dropped={:?} retained={:?} slots_busy={slots_busy} max={} auto_start={} offset={offset}",
            key.project, key.source.as_str().escape_debug(), kind.as_str(), page(&diff.queued, offset),
            page(&auto_started, offset), page(&diff.unmatched, offset), page(&diff.dropped, offset),
            page(&diff.retained, offset), settings.max_concurrent_runs, settings.starts_matching_work_automatically());
    }
}

fn sync_summary(
    kind: WorkKind,
    list: &IssueList,
    diff: &factory_github::work_queue::IntakeDiff,
) -> String {
    let partial = if list.complete {
        ""
    } else {
        " · only part of the list was read"
    };
    let newly = if diff.newly_queued.is_empty() {
        String::new()
    } else {
        format!("{} newly queued, ", diff.newly_queued.len())
    };
    let kind_label = match kind {
        WorkKind::Issue => "",
        WorkKind::PullRequest if diff.total_open == 1 => " pull request",
        WorkKind::PullRequest => " pull requests",
    };
    format!(
        "Synced {} — {} open{kind_label} ({} ready, {newly}{} unmatched){partial}",
        list.source_label, diff.total_open, diff.ready_count, diff.unmatched_count
    )
}

/// Read a private queue snapshot. Preview never reserves a sync, updates
/// verification or completion history, or starts matching work.
pub fn preview_project_intake(
    id: factory_types::IntakeId,
    intakes: factory_types::ProjectIntakes,
    done: impl FnOnce(Result<factory_github::IntakePreview, String>) + 'static,
) {
    let mut settings = crate::active_project_settings();
    settings.intakes = intakes;
    let Some(row) = settings.intakes.get(id) else {
        return done(Err("This intake is no longer available.".into()));
    };
    let kind = row.kind;
    let Some(connection) = settings.sources.get(&row.source_id) else {
        return done(Err("Connect a source to preview this intake.".into()));
    };
    let source = connection.module_source_id.clone();
    let Some(info) = crate::issue_source(&source) else {
        return done(Err("This source is unavailable.".into()));
    };
    let Some(project) = core().with_untracked(|core| issue_project(core, &settings)) else {
        return done(Err("Register the project before previewing work.".into()));
    };
    let mut queue = crate::active_work_queue();
    apply_project_settings_to_queue(&settings, &mut queue);
    let slot = module_host_slot();
    let saves = crate::issue_sources::source_saves();
    let pane_saves = crate::module_pages::pane_saves();
    run_in_background(
        "previewing an intake",
        move || {
            pane_saves.wait_for(&info.module_id.as_str().to_owned());
            saves.wait_for(&(settings.project_name, source.clone()));
            let host = slot
                .wait(HOST_START_LIMIT, &|| false)
                .map_err(|err| err.to_string())?;
            let cancel = CancelToken::new();
            queue.preview_intake(
                id,
                |filters| {
                    match kind {
                        WorkKind::Issue => host.list_issues(&source, &project, filters, &cancel),
                        WorkKind::PullRequest => {
                            host.list_pull_requests(&source, &project, filters, &cancel)
                        }
                    }
                    .map_err(|err| host_error(&err))
                },
                |target| {
                    host.lookup_work(&source, &project, target, &cancel)
                        .map_err(|err| host_error(&err))
                },
            )
        },
        move |answer| done(flatten_worker_result(answer)),
    );
}

fn launch_sync(job: SyncJob) {
    let SyncJob {
        report,
        key,
        kind,
        source,
        source_name,
        module,
        project,
        listings,
        known,
    } = job;
    let project_name = key.project.clone();
    let project_id = project.id;
    let source_id = key.source.clone();
    let from_settings = kind == SyncKind::TestAndSync;
    let quiet = kind == SyncKind::Check;
    log::info!(
        target: "bruk::work_queue",
        "work_queue.sync.start project={project_name:?} source={} mode={kind:?}", source_id.as_str().escape_debug()
    );
    let saves_key = (project_name.clone(), source.clone());
    let saves = crate::issue_sources::source_saves();
    let pane_saves = crate::module_pages::pane_saves();
    let slot = module_host_slot();
    run_in_background(
        "syncing a project's issues",
        move || {
            // What was just changed on the project's page, or on the pane of the source's module
            // (a server or key every project uses unless it has its own), is saved first.
            if let Some(module) = &module {
                pane_saves.wait_for(module);
            }
            saves.wait_for(&saves_key);
            let source = saves_key.1;
            with_host(&slot, |host| {
                let cancel = CancelToken::new();
                let fetch = |kind, filters: &[IssueFilterClause]| match kind {
                    WorkKind::Issue if from_settings && filters.is_empty() => {
                        host.test_and_sync_issues(&source, &project, filters, &cancel)
                    }
                    WorkKind::Issue => host.list_issues(&source, &project, filters, &cancel),
                    WorkKind::PullRequest => {
                        host.list_pull_requests(&source, &project, filters, &cancel)
                    }
                };
                // A requested listing already tests the connection. With no
                // intakes, verify a supported kind and discard the returned list.
                if from_settings && listings.is_empty() {
                    let kind = host
                        .issue_source(&source)
                        .and_then(|info| info.descriptor.work_kinds.first().copied())
                        .unwrap_or(WorkKind::Issue);
                    fetch(kind, &[])?;
                }
                Ok(listings
                    .into_iter()
                    .map(|listing| {
                        let result = listing.read(
                            &known,
                            |filters| fetch(listing.kind, filters).map_err(|err| host_error(&err)),
                            |target| {
                                let result = host.lookup_work(&source, &project, target, &cancel);
                                if !matches!(result, Ok(Some(_))) {
                                    let reason = if result.is_err() { "lookup_failed" } else { "not_found" };
                                    log::info!(target: "bruk::work_queue",
                                        "work_queue.sync.lookup project={:?} source={} kind={} number={} reason={reason}",
                                        saves_key.0, listing.rows[0].source_id.as_str().escape_debug(),
                                        target.kind.as_str(), target.number);
                                }
                                result.map_err(|err| host_error(&err))
                            },
                        );
                        (listing, result)
                    })
                    .collect::<Vec<_>>())
            })
        },
        move |result| {
            let result = flatten_worker_result(result);

            let mut auto_started_issues = Vec::new();
            let mut status = "skipped";
            batch(|| {
                core().with_untracked(|core| {
                    shell().update(|shell| {
                        queues().update(|queues| {
                            project_settings().update(|settings_state| {
                                queues.syncing.remove(&key);
                                if queues.discarded_syncs.remove(&key)
                                    || core.pause.blocked()
                                    || core.project_id_by_name(&project_name) != Some(project_id)
                                {
                                    return;
                                }
                                // The picker can change while the request is in flight.
                                let Some(settings) = settings_state.project_settings.get_mut(&project_name) else {
                                    return;
                                };
                                if !settings.sources.get(&source_id).is_some_and(|s| s.module_source_id == source) {
                                    return;
                                }
                                // A run started from the workflow form can own work
                                // without ever having reserved a queue card.
                                let mut busy = BTreeSet::new();
                                let runs = crate::runs::view::run_views().with_untracked(|views| {
                                    crate::runs::hold::held_runs().with_untracked(|held| {
                                        crate::runs::project_runs::try_live_and_held_runs(core, views, held, project_id)
                                    })
                                });
                                match runs {
                                    Ok(runs) => busy.extend(runs.into_iter().filter_map(|run| run.work_key)),
                                    Err(message) => {
                                        status = "failed";
                                        log::warn!(target: "bruk::work_queue", "work_queue.sync.failed project={project_name:?} source={} err=live_runs_unavailable", source_id.as_str().escape_debug());
                                        shell.status_message = Some(message);
                                        return;
                                    }
                                }
                                let Some(SyncOutcome { updated, result, diffs }) = apply_listings(
                                    result,
                                    settings,
                                    &source_id,
                                    &source_name,
                                    &busy,
                                    || queues.ensure_queue_mut(core, &project_name),
                                ) else {
                                    return;
                                };
                                if updated {
                                    let slots_busy = queues.work_queues[&project_name].busy_slots();
                                    auto_started_issues = queues.reserve_matching_work(core, settings_state, &project_name, None);
                                    for (work_kind, diff) in &diffs {
                                        log_intake(&key, *work_kind, diff, &auto_started_issues, &settings_state.project_settings[&project_name], slots_busy);
                                    }
                                    if core.selected_project_name() == project_name {
                                        queues.sync_selected_issue_for_active_project(core);
                                    }
                                }
                                // Even a failed listing invalidates the previous check.
                                if updated || result.is_err() {
                                    queues.persist_work_queue_by_name(core, &project_name);
                                    if let Some(queue) = queues.work_queues.get(&project_name) {
                                        crate::dashboard::sync_merges(core, &project_name, queue);
                                    }
                                }
                                match result {
                                    Ok(summary) => {
                                        status = "synced";
                                        log::info!(target: "bruk::work_queue", "work_queue.sync.done project={project_name:?} source={} mode={kind:?} auto_started={}", source_id.as_str().escape_debug(), auto_started_issues.len());
                                        if !quiet {
                                            shell.status_message = Some(summary.clone());
                                            settings_state.project_settings_error = None;
                                            settings_state.project_settings_feedback = Some(summary);
                                        }
                                    }
                                    Err(message) => {
                                        status = "failed";
                                        log::warn!(
                                            target: "bruk::work_queue",
                                            "work_queue.sync.failed project={project_name:?} source={} mode={kind:?} partial={updated} err=listing_failed", source_id.as_str().escape_debug()
                                        );
                                        if !quiet {
                                            shell.status_message =
                                                Some(format!("{source_name} sync failed: {message}"));
                                            settings_state.project_settings_feedback = None;
                                            settings_state.project_settings_error = Some(message);
                                        }
                                    }
                                }
                                settings_state.persist_project_settings_by_name(core, &project_name);
                            })
                        })
                    })
                })
            });
            if status == "skipped" {
                log::info!(target: "bruk::work_queue",
                    "work_queue.sync.skipped project={project_name:?} source={} reason=listing_no_longer_applicable",
                    source_id.as_str().escape_debug());
            }
            if let Some(report) = report {
                report.finish(&source_id, format!("{source_name} {status}"));
            }
            // The next check comes an interval after this sync, however it went.
            note_sync_ended(&key);

            for key in auto_started_issues {
                start_queue_item_run(&project_name, &key, super::QueueStart::Automatic);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::update_app_state;
    use crate::tests::state_for;
    use factory_storage::ProjectDatabase;
    use nsh_core::element::Runtime;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[test]
    fn working_label_add_and_removal_follow_the_items_own_source_switch() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("factory.db");
        let db = ProjectDatabase::open(&path).unwrap();
        db.register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        drop(db);
        let state = state_for(&path);
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let board = ProjectSourceId::new("board");
        settings
            .sources
            .add(factory_config::ProjectSource::new(
                board.clone(),
                "itsaplan",
            ))
            .unwrap();
        for repo_on in [true, false] {
            for (id, enabled) in [(&repo, repo_on), (&board, !repo_on)] {
                let source = settings.sources.settings_mut(id).unwrap();
                source.connected = true;
                source.add_working_label = enabled;
            }
            for (id, module, kind, enabled) in [
                (&repo, "github", WorkKind::PullRequest, repo_on),
                (&board, "itsaplan", WorkKind::Issue, !repo_on),
            ] {
                let key = WorkKey::new(id.clone(), kind, 7);
                for add in [true, false] {
                    let job = working_label_update(&state.core, &settings, &key, add);
                    assert_eq!(job.is_some(), enabled);
                    if let Some(job) = job {
                        assert_eq!(job.source.id, module);
                        assert_eq!(&job.source.source_id, id);
                        assert_eq!(job.target, key.target());
                        let (changed, untouched) = if add {
                            (job.add_labels, job.remove_labels)
                        } else {
                            (job.remove_labels, job.add_labels)
                        };
                        assert_eq!(changed, [AGENT_WORKING_LABEL]);
                        assert!(untouched.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn completed_repeats_respect_manual_runs_trust_suspension_and_project_slots() {
        use crate::work_queue::take_matching_work;
        use factory_github::{ProjectWorkQueue, QueueRunOutcome};
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        settings.auto_start_matching_work = true;
        settings.max_concurrent_runs = 1;
        let repo = settings.sources.first().unwrap().id.clone();
        for name in ["Paused", "All"] {
            let mut row = ProjectIntake::new(name, repo.clone(), WorkKind::Issue);
            row.workflow_name = Some("Review".into());
            row.accept_done = true;
            row.include_already_completed = true;
            if name == "Paused" {
                row.filters.push(IssueFilterClause::label("paused"));
            }
            settings.intakes.add(row).unwrap();
        }
        let mut queue = ProjectWorkQueue::empty("web");
        let key = |n| WorkKey::new(repo.clone(), WorkKind::Issue, n);
        let listing = Listing::for_source(&settings.intakes, &repo).pop().unwrap();
        let result = listing.read(
            &BTreeSet::new(),
            |_| {
                let issue = |n| {
                    Issue::new(n, "Done", "")
                        .with_author_trusted(n != 2)
                        .with_completed_at("2024-01-01T00:00:00Z")
                };
                Ok(IssueList::new(
                    "web",
                    vec![
                        issue(1).with_label("paused"),
                        issue(2),
                        issue(3),
                        issue(4),
                        issue(5),
                    ],
                ))
            },
            |_| unreachable!(),
        );
        // The intake suspends after discovery starts. Its results still belong in the queue.
        let paused = settings.intakes.iter().next().unwrap().id;
        settings
            .intakes
            .edit(paused, |row| {
                row.failure_streak = 2;
                row.suspended = true;
            })
            .unwrap();
        apply_listings(
            Ok(vec![(listing, result)]),
            &mut settings,
            &repo,
            "Tracker",
            &BTreeSet::from([key(3)]),
            || &mut queue,
        )
        .unwrap();
        assert!(queue.work_item(&key(2)).is_none());
        assert!(queue.work_item(&key(3)).unwrap().completed_in_tracker());
        let take = |queue: &mut ProjectWorkQueue| {
            take_matching_work(queue, &settings, &Default::default(), None)
        };
        assert_eq!(take(&mut queue), [key(4)]);
        assert!(take(&mut queue).is_empty());
        let number = queue.work_item(&key(4)).unwrap().run_number.unwrap();
        queue.finish_item_run(&key(4), number, QueueRunOutcome::Succeeded);
        assert_eq!(take(&mut queue), [key(5)]);
        assert_eq!(queue.waiting_count(), 1);
    }

    #[test]
    fn concurrent_syncs_share_slots_and_skip_suspended_and_untrusted_work() {
        use crate::work_queue::take_matching_work;
        use factory_github::{ProjectWorkQueue, QueueRunOutcome};
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        settings.auto_start_matching_work = true;
        settings.max_concurrent_runs = 1;
        let repo = settings.sources.first().unwrap().id.clone();
        let board = ProjectSourceId::new("board");
        settings
            .sources
            .add(factory_config::ProjectSource::new(
                board.clone(),
                "itsaplan",
            ))
            .unwrap();
        for (name, source) in [("Paused", &repo), ("Repo", &repo), ("Board", &board)] {
            let mut row = ProjectIntake::new(name, source.clone(), WorkKind::Issue);
            row.workflow_name = Some("Fix".into());
            if name == "Paused" {
                row.suspended = true;
                row.filters.push(IssueFilterClause::label("paused"));
            }
            settings.intakes.add(row).unwrap();
        }
        let key = |id: &ProjectSourceId, n| WorkKey::new(id.clone(), WorkKind::Issue, n);
        let ready = Issue::new(7, "Ready", "").with_author_trusted(true);
        let read = |source: &ProjectSourceId,
                    settings: &factory_config::ProjectSettings,
                    queue: &mut ProjectWorkQueue| {
            let listing = Listing::for_source(&settings.intakes, source)
                .pop()
                .unwrap();
            let known = queue.begin_source_sync(source);
            let mut issues = vec![ready.clone()];
            if source == &repo {
                issues.insert(
                    0,
                    Issue::new(1, "Paused", "")
                        .with_author_trusted(true)
                        .with_label("paused"),
                );
                issues.push(Issue::new(2, "Untrusted", "").with_author_trusted(false));
            }
            let result = listing.read(
                &known,
                |_| Ok(IssueList::new("web", issues.clone())),
                |_| unreachable!(),
            );
            (listing, result)
        };
        for (first, second) in [(&repo, &board), (&board, &repo)] {
            let mut queue = ProjectWorkQueue::empty("web");
            let seed = read(&repo, &settings, &mut queue);
            apply_listings(
                Ok(vec![seed]),
                &mut settings,
                &repo,
                "Repo",
                &BTreeSet::new(),
                || &mut queue,
            )
            .unwrap();
            queue.queue_unmatched_issue(&key(&repo, 2)).unwrap();
            let a = read(first, &settings, &mut queue);
            let b = read(second, &settings, &mut queue);
            let take = |queue: &mut ProjectWorkQueue,
                        settings: &factory_config::ProjectSettings| {
                take_matching_work(queue, settings, &Default::default(), None)
            };
            assert!(take(&mut queue, &settings).is_empty());
            apply_listings(
                Ok(vec![a]),
                &mut settings,
                first,
                "Tracker",
                &BTreeSet::new(),
                || &mut queue,
            )
            .unwrap();
            assert_eq!(take(&mut queue, &settings), [key(first, 7)]);
            apply_listings(
                Ok(vec![b]),
                &mut settings,
                second,
                "Tracker",
                &BTreeSet::new(),
                || &mut queue,
            )
            .unwrap();
            assert!(take(&mut queue, &settings).is_empty());
            assert_eq!(queue.busy_slots(), 1);
            let active = key(first, 7);
            let run = queue.work_item(&active).unwrap().run_number.unwrap();
            assert!(queue.finish_item_run(&active, run, QueueRunOutcome::Succeeded));
            assert_eq!(take(&mut queue, &settings), [key(second, 7)]);
            assert_eq!(queue.waiting_count(), 2);
            let mut extra_capacity = settings.clone();
            extra_capacity.max_concurrent_runs = 3;
            assert!(take(&mut queue, &extra_capacity).is_empty());
        }
    }

    #[test]
    fn missing_work_survives_offline_and_absent_lookups_until_confirmed_closed() {
        use factory_module_api::issues::TrackerState;
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let mut bugs = ProjectIntake::new("Bugs", repo.clone(), WorkKind::Issue);
        bugs.workflow_name = Some("Fix".into());
        settings.intakes.add(bugs).unwrap();
        let mut queue = factory_github::ProjectWorkQueue::empty("web");
        let key = WorkKey::new(repo.clone(), WorkKind::Issue, 1);
        let old = Issue::new(1, "Old", "")
            .with_author_trusted(true)
            .with_body("Original");
        let recent = Issue::new(2, "Recent", "").with_author_trusted(true);
        let first = Listing::for_source(&settings.intakes, &repo).pop().unwrap();
        let read = first.read(
            &BTreeSet::new(),
            |_| Ok(IssueList::new("web", vec![old.clone(), recent.clone()])),
            |_| unreachable!(),
        );
        apply_listings(
            Ok(vec![(first, read)]),
            &mut settings,
            &repo,
            "Tracker",
            &BTreeSet::new(),
            || &mut queue,
        )
        .unwrap();
        assert!(queue.automatic_start_allowed(queue.work_item(&key).unwrap()));
        let before = queue.clone();

        // The stand-in source only lists recent work, even on a complete page.
        let mut sync = |queue: &mut factory_github::ProjectWorkQueue,
                        response: Result<Option<Issue>, String>| {
            let listing = Listing::for_source(&settings.intakes, &repo).pop().unwrap();
            let mut known = queue.tracked_keys(&repo);
            known.insert(WorkKey::new(repo.clone(), WorkKind::PullRequest, 3));
            known.insert(WorkKey::new(
                ProjectSourceId::new("other"),
                WorkKind::Issue,
                4,
            ));
            let mut calls = Vec::new();
            let result = listing.read(
                &known,
                |_| Ok(IssueList::new("web", vec![recent.clone()])),
                |target| {
                    calls.push(target);
                    response.clone()
                },
            );
            assert_eq!(calls, [WorkTarget::issue(1)]);
            apply_listings(
                Ok(vec![(listing, result)]),
                &mut settings,
                &repo,
                "Tracker",
                &BTreeSet::new(),
                || queue,
            )
            .unwrap()
        };
        let offline = sync(&mut queue, Err("offline".into()));
        assert!(offline.result.unwrap_err().contains("offline"));
        assert!(offline.diffs[0].1.dropped.is_empty());
        assert!(!queue.automatic_start_allowed(queue.work_item(&key).unwrap()));
        assert_eq!(queue.items, before.items);
        assert_eq!(queue.snapshot(&key), before.snapshot(&key));
        let absent = sync(&mut queue, Ok(None));
        assert!(absent.result.is_ok());
        assert!(!queue.automatic_start_allowed(queue.work_item(&key).unwrap()));
        assert_eq!(queue.items, before.items);
        assert_eq!(queue.snapshot(&key), before.snapshot(&key));

        let closed = old
            .clone()
            .with_completed_at("2026-10-02T12:00:00Z")
            .with_tracker_state(TrackerState::new("closed", "Closed", true));
        let recovered = sync(&mut queue, Ok(Some(closed.clone())));
        assert!(recovered.result.is_ok());
        assert_eq!(recovered.diffs[0].1.dropped, [1]);
        assert_eq!(recovered.diffs[0].1.queued, [2]);
        assert!(queue.work_item(&key).unwrap().completed_in_tracker());
        assert_eq!(queue.snapshot(&key), Some(&closed));
        assert!(queue.known_issue(&key).is_none());
        sync(&mut queue, Ok(None));
        assert!(queue.work_item(&key).unwrap().completed_in_tracker());
        sync(&mut queue, Ok(Some(old.clone())));
        assert_eq!(queue.known_issue(&key), Some(old));
        assert!(queue.automatic_start_allowed(queue.work_item(&key).unwrap()));
        assert!(settings.sources.get(&repo).unwrap().settings.connected);
    }

    #[test]
    fn earlier_search_failure_preserves_existing_work_and_blocks_fallback() {
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let mut first = ProjectIntake::new("Team", repo.clone(), WorkKind::Issue);
        first
            .filters
            .push(IssueFilterClause::raw("team", "eng", false));
        settings.intakes.add(first).unwrap();
        settings
            .intakes
            .add(ProjectIntake::new(
                "Fallback",
                repo.clone(),
                WorkKind::Issue,
            ))
            .unwrap();
        let mut queue = factory_github::ProjectWorkQueue::empty("web");
        queue.intakes = settings.intakes.clone();
        let issue = |n| Issue::new(n, "Work", "").with_author_trusted(true);
        queue.apply_issue_list(
            &repo,
            WorkKind::Issue,
            "Tracker",
            &IssueList::new("web", vec![issue(1)]),
        );
        let before = queue.items.clone();
        assert_eq!(before.len(), 1);
        for failure in [
            Err("offline".to_owned()),
            Ok(IssueList::new("web", vec![])),
            Ok(IssueList::new("web", vec![])
                .with_server_filtered(true)
                .with_complete(false)),
        ] {
            let listing = Listing::for_source(&settings.intakes, &repo).pop().unwrap();
            let result = listing.read(
                &BTreeSet::new(),
                |filters| {
                    if filters.is_empty() {
                        Ok(IssueList::new("web", vec![issue(2)]))
                    } else {
                        failure.clone()
                    }
                },
                |_| unreachable!(),
            );
            let outcome = apply_listings(
                Ok(vec![(listing, result)]),
                &mut settings,
                &repo,
                "Tracker",
                &BTreeSet::new(),
                || &mut queue,
            );
            assert!(matches!(
                outcome,
                Some(SyncOutcome {
                    updated: false,
                    result: Err(_),
                    ..
                })
            ));
            assert_eq!(queue.items, before);
        }
    }

    #[test]
    fn disabling_issues_during_sync_keeps_the_requested_pull_requests() {
        use factory_module_api::issues::PullRequest;
        use factory_types::ProjectIntake;
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let issue = ProjectIntake::new("Bugs", repo.clone(), WorkKind::Issue);
        let id = issue.id;
        settings.intakes.add(issue).unwrap();
        for name in ["Reviews", "Fallback"] {
            settings
                .intakes
                .add(ProjectIntake::new(
                    name,
                    repo.clone(),
                    WorkKind::PullRequest,
                ))
                .unwrap();
        }
        let listings = Listing::for_source(&settings.intakes, &repo);
        assert_eq!(listings.len(), 2);
        settings
            .intakes
            .edit(id, |row| row.enabled = false)
            .unwrap();
        let results = listings
            .into_iter()
            .map(|listing| {
                let mut issue = Issue::new(1, "Work", "").with_author_trusted(true);
                if listing.kind == WorkKind::PullRequest {
                    issue = issue.with_pull_request(PullRequest::new(
                        "fix",
                        "main",
                        "abc",
                        false,
                        "refs/pull/1/head",
                    ));
                }
                let result = listing.read(
                    &BTreeSet::new(),
                    |_| Ok(IssueList::new("web", vec![issue.clone()])),
                    |_| unreachable!(),
                );
                (listing, result)
            })
            .collect();
        let mut queue = factory_github::ProjectWorkQueue::empty("web");
        let outcome = apply_listings(
            Ok(results),
            &mut settings,
            &repo,
            "Tracker",
            &BTreeSet::new(),
            || &mut queue,
        )
        .unwrap();
        assert!(outcome.updated && outcome.result.is_ok());
        assert_eq!(queue.known_work().len(), 1);
        assert_eq!(
            queue.items[0].work_key,
            WorkKey::new(repo.clone(), WorkKind::PullRequest, 1)
        );
        assert_eq!(
            settings.sources.get(&repo).unwrap().settings.open_counts,
            std::collections::BTreeMap::from([(WorkKind::PullRequest, 1)])
        );
    }

    #[test]
    fn manual_sync_launches_idle_sources_while_a_source_test_is_pending() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("factory.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db
            .register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let board = factory_types::ProjectSourceId::new("custom-board");
        settings
            .sources
            .add(factory_config::ProjectSource::new(
                board.clone(),
                "itsaplan",
            ))
            .unwrap();
        settings
            .intakes
            .add(factory_types::ProjectIntake::new(
                "Issues",
                repo.clone(),
                WorkKind::Issue,
            ))
            .unwrap();
        db.save_project_settings(project.id, &settings).unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let state = state_for(&path);
        update_app_state(|s| s.set(state));

        let key = SyncKey::new("web", &board);
        assert!(prepare_sync(key.clone(), SyncKind::Check).is_none());
        assert!(prepare_sync(key.clone(), SyncKind::Sync).is_none());
        let test = prepare_sync(key.clone(), SyncKind::TestAndSync).unwrap();
        assert_eq!(test.source, "itsaplan");
        assert!(test.listings.is_empty());
        assert!(matches!(
            apply_listings(
                Ok(Vec::new()),
                &mut settings,
                &board,
                "Board",
                &BTreeSet::new(),
                || panic!("verification must not touch the queue")
            ),
            Some(SyncOutcome {
                updated: false,
                result: Ok(_),
                ..
            })
        ));
        let verified = &settings.sources.get(&board).unwrap().settings;
        assert!(verified.connected);
        assert!(verified.open_counts.is_empty());
        assert!(crate::project_issue_source_syncing(&board));
        assert!(!crate::project_issue_source_syncing(&repo));
        assert!(!crate::all_issue_sources_syncing());
        let jobs = prepare_project_sync("web");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].key.source, repo);
        assert!(crate::all_issue_sources_syncing());
        assert!(prepare_project_sync("web").is_empty());
        assert!(prepare_sync(key.clone(), SyncKind::Check).is_none());
        assert!(prepare_sync(key, SyncKind::TestAndSync).is_none());
    }

    /// A tracker whose list leaves out work the queue already knows, as a completion window does.
    struct ClosedHistory {
        settings: factory_config::ProjectSettings,
        queue: factory_github::ProjectWorkQueue,
        repo: ProjectSourceId,
        /// Every issue as the tracker has it now, listed or not.
        tracker: BTreeMap<u32, Issue>,
        /// The issues whose lookups fail.
        unreadable: BTreeSet<u32>,
    }

    impl ClosedHistory {
        /// The queue after a sync that listed every one of `issues`.
        fn new(
            intakes: impl FnOnce(&ProjectSourceId) -> Vec<ProjectIntake>,
            issues: impl IntoIterator<Item = Issue>,
        ) -> Self {
            let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
            let repo = settings.sources.first().unwrap().id.clone();
            for row in intakes(&repo) {
                settings.intakes.add(row).unwrap();
            }
            let mut history = Self {
                settings,
                queue: factory_github::ProjectWorkQueue::empty("web"),
                repo,
                tracker: issues
                    .into_iter()
                    .map(|issue| (issue.number, issue))
                    .collect(),
                unreadable: BTreeSet::new(),
            };
            history.list_everything();
            history
        }

        fn key(&self, number: u32) -> WorkKey {
            WorkKey::new(self.repo.clone(), WorkKind::Issue, number)
        }

        fn list_everything(&mut self) {
            let all: Vec<_> = self.tracker.keys().copied().collect();
            let (lookups, _) = self.sync(&all, true);
            assert!(lookups.is_empty(), "listed work needs no lookup");
        }

        /// One sync whose list holds only `listed`: the numbers it looked up, in order, and what
        /// it changed.
        fn sync(&mut self, listed: &[u32], complete: bool) -> (Vec<u32>, IntakeDiff) {
            let page = listed.iter().map(|n| self.tracker[n].clone()).collect();
            let (lookups, outcome) =
                self.sync_page(Ok(IssueList::new("web", page).with_complete(complete)));
            assert!(outcome.result.is_ok());
            let (_, diff) = outcome.diffs.into_iter().next().unwrap();
            (lookups, diff)
        }

        fn sync_page(&mut self, page: Result<IssueList, String>) -> (Vec<u32>, SyncOutcome) {
            self.sync_during(page, |_| ())
        }

        /// One sync, with `meanwhile` happening after its lookups and before they're applied.
        fn sync_during(
            &mut self,
            page: Result<IssueList, String>,
            meanwhile: impl FnOnce(&mut Self),
        ) -> (Vec<u32>, SyncOutcome) {
            let known = self.queue.begin_source_sync(&self.repo);
            let listing = Listing::for_source(&self.settings.intakes, &self.repo)
                .into_iter()
                .find(|listing| listing.kind == WorkKind::Issue)
                .unwrap();
            let mut lookups = Vec::new();
            let result = listing.read(
                &known,
                |_| page.clone(),
                |target| {
                    assert_eq!(target.kind, WorkKind::Issue);
                    lookups.push(target.number);
                    if self.unreadable.contains(&target.number) {
                        return Err("not found".into());
                    }
                    Ok(self.tracker.get(&target.number).cloned())
                },
            );
            meanwhile(self);
            let outcome = apply_listings(
                Ok(vec![(listing, result)]),
                &mut self.settings,
                &self.repo,
                "Tracker",
                &BTreeSet::new(),
                || &mut self.queue,
            )
            .unwrap();
            (lookups, outcome)
        }

        /// Only issues in `state` count as done from now on.
        fn choose_done(&mut self, state: &str) {
            self.settings
                .sources
                .settings_mut(&self.repo)
                .unwrap()
                .set_completion_states(
                    WorkKind::Issue,
                    BTreeMap::from([(state.to_owned(), state.to_owned())]),
                )
                .unwrap();
            self.queue
                .check_all_closed_work(&self.repo, WorkKind::Issue);
        }

        /// The numbers of the cards on the queue.
        fn cards(&self) -> Vec<u32> {
            sorted(
                self.queue
                    .items
                    .iter()
                    .map(|item| item.work_key.number)
                    .collect(),
            )
        }

        /// Bruk quits and starts again: the settings and queue go through the database.
        fn relaunch(&mut self) {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("factory.db");
            let db = ProjectDatabase::open(&path).unwrap();
            let project = db
                .register_project("web", temp.path().join("web"), "main", "")
                .unwrap();
            db.save_project_settings_and_queue(project.id, &self.settings, &self.queue)
                .unwrap();
            drop(db);
            let mut state = state_for(&path);
            self.settings = state.settings.project_settings.remove("web").unwrap();
            self.queue = state.queues.work_queues.remove("web").unwrap();
        }
    }

    fn all_issues(repo: &ProjectSourceId) -> Vec<ProjectIntake> {
        let mut row = ProjectIntake::new("All", repo.clone(), WorkKind::Issue);
        row.workflow_name = Some("Fix".into());
        vec![row]
    }

    fn open_issue(number: u32) -> Issue {
        Issue::new(number, format!("Issue {number}"), "").with_author_trusted(true)
    }

    fn closed_issue(number: u32) -> Issue {
        open_issue(number).with_completed_at("2024-01-01T00:00:00Z")
    }

    /// `from` down to `to`, the order older closed work is checked in.
    fn down(from: u32, to: u32) -> Vec<u32> {
        (to..=from).rev().collect()
    }

    fn sorted(mut numbers: Vec<u32>) -> Vec<u32> {
        numbers.sort_unstable();
        numbers
    }

    #[test]
    fn older_closed_work_is_looked_up_twenty_at_a_time_and_then_from_the_top_again() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=500).map(closed_issue));
        for sync in 0..26 {
            // Complete and partial lists take turns: both follow the same rule.
            let (lookups, _) = history.sync(&[], sync % 2 == 0);
            let top = 500 - 20 * (sync % 25);
            assert_eq!(lookups, down(top, top - 19), "sync {}", sync + 1);
        }
    }

    #[test]
    fn older_closed_work_is_all_reached_however_often_bruk_is_relaunched() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=60).map(closed_issue));
        for (from, to) in [(60, 41), (40, 21), (20, 1), (60, 41)] {
            history.relaunch();
            assert_eq!(history.sync(&[], true).0, down(from, to));
        }
    }

    #[test]
    fn listed_items_failed_lists_and_previews_leave_the_rotation_where_it_was() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=50).map(closed_issue));
        // The ten the list returned are fresh already and take none of the twenty turns.
        assert_eq!(history.sync(&down(50, 41), true).0, down(40, 21));

        let (lookups, outcome) = history.sync_page(Err("offline".into()));
        assert!(lookups.is_empty() && outcome.result.is_err());
        let mut calls = Vec::new();
        let preview = history
            .queue
            .preview_intake(
                history.settings.intakes.iter().next().unwrap().id,
                |_| Ok(IssueList::new("web", vec![])),
                |target| {
                    calls.push(target.number);
                    Ok(history.tracker.get(&target.number).cloned())
                },
            )
            .unwrap();
        assert_eq!((calls, preview.matching), (vec![], 50));

        assert_eq!(history.sync(&[], true).0, down(20, 1));
        assert_eq!(history.sync(&[], true).0, down(50, 31));
    }

    #[test]
    fn open_work_and_cards_outside_done_are_looked_up_on_every_sync() {
        use factory_github::{QueueRunOutcome, WorkQueueStage};
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        // #1 and #2 close during and after a run. #131 waits in Unmatched.
        let mut history = ClosedHistory::new(
            all_issues,
            (1..=2)
                .map(open_issue)
                .chain((3..=62).map(closed_issue))
                .chain((101..=130).map(open_issue))
                .chain([open_issue(131).with_author_trusted(false)]),
        );
        let (running, stopped) = (history.key(1), history.key(2));
        history.queue.start_issue(&running).unwrap();
        let run = history.queue.start_issue(&stopped).unwrap();
        assert!(
            history
                .queue
                .finish_item_run(&stopped, run, QueueRunOutcome::Stopped)
        );
        for number in 1..=2 {
            history.tracker.insert(number, closed_issue(number));
        }
        history.list_everything();
        let always: BTreeSet<u32> = (1..=2).chain(101..=131).collect();
        for (sync, top) in [62, 42, 22, 62].into_iter().enumerate() {
            let stage = |key| history.queue.work_item(key).unwrap().stage;
            assert_eq!(stage(&running), WorkQueueStage::InProgress);
            assert_eq!(stage(&stopped), WorkQueueStage::WorkedOn);
            let (lookups, _) = history.sync(&[], sync % 2 == 0);
            let (checked, rotated): (Vec<_>, Vec<_>) =
                lookups.into_iter().partition(|n| always.contains(n));
            assert_eq!(sorted(checked), Vec::from_iter(always.clone()));
            assert_eq!(rotated, down(top, top - 19), "sync {}", sync + 1);
        }
    }

    #[test]
    fn reopened_work_returns_to_intake_when_listed_or_when_its_turn_comes() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=41).map(closed_issue));
        // The list shows that #5 is open again, but leaves out #10.
        for number in [5, 10] {
            history.tracker.insert(number, open_issue(number));
        }
        let (listed, missing) = (history.key(5), history.key(10));
        let (lookups, diff) = history.sync(&[5], true);
        assert_eq!(lookups, down(41, 22));
        assert_eq!(diff.newly_queued, std::slice::from_ref(&listed));
        assert!(
            history
                .queue
                .work_item(&missing)
                .unwrap()
                .completed_in_tracker()
        );

        let (lookups, diff) = history.sync(&[5], true);
        assert_eq!(lookups, [down(21, 6), down(4, 1)].concat());
        assert_eq!(diff.newly_queued, std::slice::from_ref(&missing));
        for key in [&listed, &missing] {
            let item = history.queue.work_item(key).unwrap();
            assert!(history.queue.automatic_start_allowed(item));
        }
        // Open again, it's checked on every sync.
        assert!(history.sync(&[5], true).0.contains(&10));
    }

    #[test]
    fn completions_an_enabled_intake_repeats_are_looked_up_on_every_sync() {
        use factory_github::{QueueRunOutcome, WorkQueueStage};
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        // 2026-01-01, between the older completions and the recent ones.
        const SINCE_MS: i64 = 1_767_225_600_000;
        let recent = |n| open_issue(n).with_completed_at("2026-06-01T00:00:00Z");
        let mut history = ClosedHistory::new(
            |repo| {
                let mut rows = all_issues(repo);
                rows[0].accept_done = true;
                rows[0].accept_done_since_ms = Some(SINCE_MS);
                // Neither of these repeats this source's issues.
                for (name, kind, enabled) in [
                    ("Off", WorkKind::Issue, false),
                    ("Pulls", WorkKind::PullRequest, true),
                ] {
                    let mut row = ProjectIntake::new(name, repo.clone(), kind);
                    row.enabled = enabled;
                    row.accept_done = true;
                    row.include_already_completed = true;
                    rows.push(row);
                }
                rows
            },
            (1..=25).map(recent).chain((26..=65).map(closed_issue)),
        );
        let repeats: BTreeSet<_> = (1..=25).map(|n| history.key(n)).collect();
        for top in [65, 45] {
            // Each finished run puts its card back in Done, where only a fresh check repeats it.
            for key in &repeats {
                let run = history.queue.start_issue(key).unwrap();
                assert!(
                    history
                        .queue
                        .finish_item_run(key, run, QueueRunOutcome::Succeeded)
                );
                let item = history.queue.work_item(key).unwrap();
                assert_eq!(item.stage, WorkQueueStage::Done);
            }
            let (lookups, diff) = history.sync(&[], true);
            let (accepted, rotated): (Vec<_>, Vec<_>) = lookups.into_iter().partition(|n| *n <= 25);
            assert_eq!(sorted(accepted), Vec::from_iter(1..=25));
            assert_eq!(rotated, down(top, top - 19));
            assert_eq!(BTreeSet::from_iter(diff.newly_queued), repeats);
        }
    }

    #[test]
    fn closed_work_awaiting_its_turn_stays_put_unverified_and_cannot_start() {
        use crate::work_queue::take_matching_work;
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=30).map(closed_issue));
        history.settings.auto_start_matching_work = true;
        let before = history.queue.clone();
        let (lookups, diff) = history.sync(&[], true);
        assert_eq!(lookups, down(30, 11));
        assert!(diff.dropped.is_empty() && diff.queued.is_empty());
        assert!(diff.retained.iter().all(|(number, _)| *number > 10));
        assert_eq!(diff.total_open, 0);
        assert_eq!(history.queue.items.len(), before.items.len());
        for number in 1..=10 {
            let key = history.key(number);
            assert_eq!(history.queue.work_item(&key), before.work_item(&key));
            assert_eq!(history.queue.snapshot(&key), before.snapshot(&key));
            assert!(history.queue.known_issue(&key).is_none(), "still closed");
            assert!(history.queue.start_issue(&key).is_err());
        }
        let saved = serde_json::to_value(&history.queue).unwrap();
        let verified: BTreeSet<WorkKey> =
            serde_json::from_value(saved["verified_work"].clone()).unwrap();
        assert_eq!(verified, (11..=30).map(|n| history.key(n)).collect());

        // An intake that now takes older completions still waits for each to be checked.
        let previous = history.settings.intakes.clone();
        let id = previous.iter().next().unwrap().id;
        history
            .settings
            .intakes
            .edit(id, |row| {
                row.accept_done = true;
                row.include_already_completed = true;
            })
            .unwrap();
        history
            .queue
            .reconcile_intakes(&previous, &history.settings.intakes);
        assert!(
            take_matching_work(
                &mut history.queue,
                &history.settings,
                &Default::default(),
                None
            )
            .is_empty()
        );
        let (lookups, diff) = history.sync(&[], true);
        assert_eq!(sorted(lookups), Vec::from_iter(1..=30));
        assert_eq!(diff.newly_queued.len(), 30);
    }

    #[test]
    fn a_saved_done_choice_tries_failed_lookups_again_while_any_are_answered() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=60).map(closed_issue));
        // Closed no longer counts as done, so each card goes once its issue is read.
        history.choose_done("released");

        let only_seven = || BTreeSet::from([7]);
        for (unreadable, expected, cards) in [
            // None of the first try is answered, so all of it is tried again.
            (BTreeSet::from_iter(1..=60), down(60, 1), down(60, 1)),
            (BTreeSet::from_iter(1..=30), down(60, 1), down(30, 1)),
            // What's tried again comes on top of the twenty.
            (only_seven(), [down(60, 41), down(30, 1)].concat(), vec![7]),
            // #7 is gone from the tracker. A try that's answered for nothing is the last.
            (only_seven(), [down(40, 21), vec![7]].concat(), vec![7]),
            (only_seven(), down(20, 1), vec![7]),
            (only_seven(), down(60, 41), vec![7]),
        ] {
            // What's left to check outlasts a relaunch, before the first try and between tries.
            history.relaunch();
            history.unreadable = unreadable;
            let (lookups, _) = history.sync_page(Ok(IssueList::new("web", vec![])));
            assert_eq!(lookups, expected);
            assert_eq!(history.cards(), sorted(cards));
        }
    }

    #[test]
    fn a_done_choice_saved_while_a_sync_checks_an_earlier_one_gets_a_check_of_everything() {
        use factory_module_api::issues::TrackerState;
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let closed = |number| {
            closed_issue(number).with_tracker_state(TrackerState::new("closed", "Closed", true))
        };
        // Closed counts as done by the first choice and not by the second, or the other way round.
        for (first, second, kept) in [
            ("closed", "released", vec![]),
            ("released", "closed", down(60, 11)),
        ] {
            let mut history = ClosedHistory::new(all_issues, (1..=60).map(closed));
            history.choose_done(first);
            history.unreadable = (1..=10).collect();
            let none = || Ok(IssueList::new("web", vec![]));
            let (lookups, _) = history.sync_during(none(), |history| {
                history.choose_done(second);
                // Someone reopens an issue the sync has read already.
                history.tracker.insert(60, open_issue(60));
            });
            assert_eq!(lookups, down(60, 1));
            // What the sync read is judged by the second choice. The rest keeps its card for now.
            assert_eq!(
                history.cards(),
                sorted([kept.clone(), down(10, 1)].concat())
            );

            // The second choice's own check covers everything, and is tried again in full when
            // nothing answers, whatever the first one's sync read or failed to read.
            history.unreadable = (1..=60).collect();
            for _ in 0..2 {
                history.relaunch();
                assert_eq!(history.sync_page(none()).0, down(60, 1));
                history.unreadable.clear();
            }
            let cards = if kept.is_empty() {
                vec![60]
            } else {
                down(60, 1)
            };
            assert_eq!(history.cards(), sorted(cards));
            let reopened = history.queue.work_item(&history.key(60)).unwrap();
            assert_eq!(
                reopened.stage,
                factory_github::WorkQueueStage::ReadyForAgents
            );
            assert_eq!(history.sync(&[], true).0.len(), 20 + 1, "#60 and a turn");
        }
    }

    #[test]
    fn a_done_choice_saved_during_a_sync_still_gets_its_own_check_of_everything() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let mut history = ClosedHistory::new(all_issues, (1..=60).map(closed_issue));
        let repo = history.repo.clone();
        let mut turns = history
            .queue
            .begin_source_sync(&repo)
            .closed(WorkKind::Issue);
        for number in down(60, 41) {
            assert!(turns.take(number));
        }
        assert!(!turns.take(40));
        history.queue.check_all_closed_work(&repo, WorkKind::Issue);
        history
            .queue
            .finish_closed_checks(&repo, WorkKind::Issue, &turns);

        assert_eq!(sorted(history.sync(&[], true).0), Vec::from_iter(1..=60));
        assert_eq!(history.sync(&[], true).0, down(40, 21));
    }

    #[test]
    fn a_saved_done_choice_checks_all_closed_work_of_that_kind_once() {
        use factory_module_api::issues::{PullRequest, TrackerState};
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("factory.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db
            .register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let kinds = [WorkKind::Issue, WorkKind::PullRequest];
        let closed = |kind, number| {
            let issue = closed_issue(number)
                .with_tracker_state(TrackerState::new("closed", "Closed", true));
            match kind {
                WorkKind::Issue => issue,
                WorkKind::PullRequest => issue.with_pull_request(PullRequest::new(
                    "fix",
                    "main",
                    "abc",
                    false,
                    "refs/pull/1/head",
                )),
            }
        };
        let mut queue = factory_github::ProjectWorkQueue::empty("web");
        for kind in kinds {
            settings
                .intakes
                .add(ProjectIntake::new(kind.as_str(), repo.clone(), kind))
                .unwrap();
            queue.intakes = settings.intakes.clone();
            let issues = (1..=60).map(|number| closed(kind, number)).collect();
            queue.apply_issue_list(&repo, kind, "GitHub", &IssueList::new("web", issues));
        }
        assert_eq!(queue.items.len(), 120);
        db.save_project_settings_and_queue(project.id, &settings, &queue)
            .unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        update_app_state(|state| state.set(state_for(&path)));

        // One sync of both kinds, whose lists return nothing: what each kind looked up.
        let sync = |online: bool| {
            let key = SyncKey::new("web", &repo);
            let SyncJob {
                listings, known, ..
            } = prepare_sync(key.clone(), SyncKind::Sync).unwrap();
            let mut lookups = BTreeMap::from(kinds.map(|kind| (kind, Vec::new())));
            let results = listings
                .into_iter()
                .map(|listing| {
                    let result = listing.read(
                        &known,
                        |_| {
                            if online {
                                Ok(IssueList::new("web", vec![]))
                            } else {
                                Err("offline".into())
                            }
                        },
                        |target| {
                            lookups.get_mut(&target.kind).unwrap().push(target.number);
                            Ok(Some(closed(target.kind, target.number)))
                        },
                    );
                    (listing, result)
                })
                .collect();
            queues().update(|queues| {
                queues.syncing.remove(&key);
                project_settings().update(|state| {
                    let outcome = apply_listings(
                        Ok(results),
                        state.project_settings.get_mut("web").unwrap(),
                        &repo,
                        "GitHub",
                        &BTreeSet::new(),
                        || queues.work_queues.get_mut("web").unwrap(),
                    )
                    .unwrap();
                    assert_eq!(outcome.result.is_ok(), online);
                })
            });
            kinds.map(|kind| lookups.remove(&kind).unwrap())
        };
        let done_cards = |kind| {
            queues().with_untracked(|queues| {
                let items = &queues.work_queues["web"].items;
                items.iter().filter(|i| i.work_key.kind == kind).count()
            })
        };
        assert_eq!(sync(true), [down(60, 41), down(60, 41)]);

        // Closed no longer counts as done, so every older issue's card has to go.
        assert!(crate::save_project_completion_states(
            &repo,
            WorkKind::Issue,
            BTreeMap::from([("released".into(), "Released".into())]),
        ));
        // Saving the choice also saves what it has yet to reach and where the other kind's checks
        // are, for when Bruk quits before the next sync.
        update_app_state(|state| state.set(state_for(&path)));
        assert_eq!(sync(false), [Vec::<u32>::new(), Vec::new()]);
        assert_eq!(done_cards(WorkKind::Issue), 60);
        let [issues, pulls] = sync(true);
        assert_eq!(sorted(issues), Vec::from_iter(1..=60));
        assert_eq!(pulls, down(40, 21), "the other kind's choice is unchanged");
        assert_eq!(done_cards(WorkKind::Issue), 0);
        assert_eq!(done_cards(WorkKind::PullRequest), 60);

        let [issues, pulls] = sync(true);
        assert_eq!(issues.len(), 20, "only the next sync checks them all");
        assert_eq!(pulls, down(20, 1));
    }
}
