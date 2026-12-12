//! Issue sources modules contribute (`issues.backend`, BRUK-78), as Project Settings › Issues &
//! intake and the Work Queue use them: which sources there are, the settings page of the one the
//! active project takes its work from, and the project as a source is told about it.
//!
//! The list comes from the module host once it has started; until then it is read from the
//! modules Bruk will load, without loading them, so a project's filters read the same from the
//! start. A source's settings page is drawn from the schema its module gives for the project, by
//! the same settings form as a module's pane, and saved through the host, which checks it against
//! the schema and the source. Every call that reaches a module runs on a worker thread.

use std::sync::Arc;

use factory_config::ProjectSettings;
use factory_module_api::{
    CancelToken,
    issues::{Issue, IssueFilterQualifier, IssueProject, TrackerState},
    settings::{FieldProblem, SettingsMap, SettingsSchema},
};
pub use factory_modules::IssueSourceInfo;
use factory_modules::{HOST_START_LIMIT, HostError, HostState, HostWaitError, ModuleHost};
use factory_types::{
    GITHUB_ISSUE_SOURCE, IssueSourceAuthMode, IssueSourceKind, ProjectSourceId, WorkKey, WorkKind,
};
use nsh_core::prelude::*;
use serde_json::Value;

use crate::{
    host::{SettingsSaves, module_host_slot, when_module_host_ready},
    jobs::{flatten_worker_result, run_in_background},
    project_settings::project_settings,
    state::{Core, core},
};

/// The settings page of the active project's issue source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IssueSourcePage {
    /// The project the page is for.
    pub project: String,
    /// The source the page is for (`github`).
    pub source: String,
    pub schema: Option<SettingsSchema>,
    /// What is saved (defaults not filled in).
    pub values: SettingsMap,
    /// Values that weren't saved because they don't fit their fields, or the source refused them.
    pub problems: Vec<FieldProblem>,
    /// Waiting for the module host, or for the source's schema.
    pub loading: bool,
    pub error: Option<String>,
    /// The page waits for the module host to start, to read itself once it has.
    waiting_for_host: bool,
    /// Counts the reads of the page's schema, so only the newest one shows when they finish out of
    /// order.
    schema_reads: u64,
}

impl IssueSourcePage {
    /// Whether the page shows `source` for `project`.
    pub fn is_for(&self, project: &str, source: &str) -> bool {
        self.project == project && self.source == source
    }
}

#[derive(Clone, Default)]
struct IssueSourcesState {
    /// From the host that is up; `None` until it has started.
    sources: Option<Vec<IssueSourceInfo>>,
    page: IssueSourcePage,
}

fn state() -> Signal<IssueSourcesState> {
    global::<IssueSourcesState>()
}

/// Forgets the issue sources and the settings page as they were read, for a reset.
pub(crate) fn forget_everything() {
    state().set(IssueSourcesState::default());
}

/// The issue sources of the modules Bruk loads, read from them without loading them: what the
/// list is while the host starts.
fn offline_sources() -> Vec<IssueSourceInfo> {
    crate::agent_pages::modules_to_load()
        .iter()
        .flat_map(|module| {
            let manifest = module.manifest();
            module
                .issue_sources()
                .into_iter()
                .map(move |source| {
                    IssueSourceInfo::read(&manifest.id, &manifest.name, source.as_ref())
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The issue sources of the modules that are on, in load order.
pub fn issue_sources() -> Vec<IssueSourceInfo> {
    state()
        .with(|s| s.sources.clone())
        .unwrap_or_else(offline_sources)
}

pub(crate) fn issue_sources_untracked() -> Vec<IssueSourceInfo> {
    state()
        .with_untracked(|s| s.sources.clone())
        .unwrap_or_else(offline_sources)
}

/// The issue source `id`, while a module that is on contributes it.
pub fn issue_source(id: &str) -> Option<IssueSourceInfo> {
    issue_sources()
        .into_iter()
        .find(|source| source.descriptor.id.as_str() == id)
}

/// The filter qualifiers of `source`, for the intake editors and how clauses read: none for a
/// source no module that is on contributes.
pub fn issue_source_qualifiers(
    source: &IssueSourceKind,
    kind: WorkKind,
) -> Vec<IssueFilterQualifier> {
    qualifiers_in(issue_sources(), source, kind)
}

pub(crate) fn issue_source_qualifiers_untracked(
    settings: &ProjectSettings,
    kind: WorkKind,
) -> Vec<IssueFilterQualifier> {
    settings
        .issue_source()
        .map(|source| qualifiers_in(issue_sources_untracked(), &source, kind))
        .unwrap_or_default()
}

fn qualifiers_in(
    sources: Vec<IssueSourceInfo>,
    source: &IssueSourceKind,
    kind: WorkKind,
) -> Vec<IssueFilterQualifier> {
    let id = source.module_source();
    sources
        .into_iter()
        .find(|info| info.descriptor.id.as_str() == id)
        .and_then(|mut info| info.qualifiers.remove(&kind))
        .unwrap_or_default()
}

/// Why a project can't use its module source now, as Project Settings says it: the module is
/// turned off, or no module provides it. `None` when it can, or the host hasn't started.
pub fn issue_source_unavailable(source: &IssueSourceKind) -> Option<String> {
    let id = source.module_source();
    if issue_source(id).is_some() {
        return None;
    }
    let HostState::Ready(host) = module_host_slot().state() else {
        return None;
    };
    Some(match host.module_for_issue_source(id) {
        Some(module) => format!(
            "The {} module, which this source comes from, is turned off. Turn it on in Settings \u{203a} Modules.",
            module.manifest.name
        ),
        None => format!("No module provides the issue source `{id}` any more. Pick another."),
    })
}

/// Reads the list from the host that is up, after it started or a module was turned on or off,
/// and the settings page again when its source came or went.
pub(crate) fn refresh_issue_sources() {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let sources = host.issue_sources();
    // Compared with what readers see now (Bruk's own modules' sources until the host is up), so
    // the host starting with the sources expected redraws nothing.
    if issue_sources_untracked() != sources {
        state().update(|s| {
            s.sources = Some(sources);
            s.page = IssueSourcePage::default();
        });
        crate::project_settings::reapply_project_settings_to_queues();
    }
}

/// Refreshes the list once the module host has started.
pub(crate) fn refresh_issue_sources_once_modules_start() {
    let slot = module_host_slot();
    run_in_background(
        "reading issue sources once modules start",
        move || slot.wait(HOST_START_LIMIT, &|| false).is_ok(),
        |started| {
            if started == Ok(true) {
                refresh_issue_sources();
            }
        },
    );
}

/// The URL in a remote as Project Settings shows it (`origin · git@github.com:acme/api.git`).
fn remote_url(display: &str) -> Option<String> {
    let url = display
        .split_once(" \u{b7} ")
        .map_or(display, |(_, url)| url)
        .trim();
    (!url.is_empty()).then(|| url.to_owned())
}

/// Project `settings` as its issue source is told about it; `None` for a project Bruk doesn't
/// keep (Demo Mode's samples).
pub(crate) fn issue_project(core: &Core, settings: &ProjectSettings) -> Option<IssueProject> {
    let id = core.project_id_by_name(&settings.project_name)?;
    let root = core
        .project_root_by_name(&settings.project_name)
        .unwrap_or_else(|| settings.root_path.clone().into());
    let mut project = IssueProject::new(id, settings.project_name.clone(), root);
    if let Some(url) = remote_url(&settings.git_remote) {
        project = project.with_git_remote_url(url);
    }
    Some(project)
}

pub(crate) fn run_issue_source(
    core: &Core,
    settings: &ProjectSettings,
    key: &WorkKey,
) -> Option<factory_runner::RunIssueSource> {
    let source = settings.sources.get(&key.source_id)?;
    let id = &source.module_source_id;
    let info = issue_sources_untracked()
        .into_iter()
        .find(|info| info.descriptor.id.as_str() == id);
    factory_runner::RunIssueSource::for_work(
        key,
        [factory_runner::RunIssueSource {
            source_id: source.id.clone(),
            id: id.to_owned(),
            name: info
                .as_ref()
                .map_or_else(|| id.to_owned(), |info| info.descriptor.name.clone()),
            module_name: info
                .as_ref()
                .map_or_else(|| id.to_owned(), |info| info.module_name.clone()),
            project: issue_project(core, settings)?,
        }],
    )
}

/// Reads a project's states for one work kind. Call from the UI thread.
pub fn tracker_states(
    project: &str,
    source_id: &ProjectSourceId,
    kind: WorkKind,
    cancel: CancelToken,
    done: impl FnOnce(Result<Vec<TrackerState>, String>) + 'static,
) {
    read_tracker(
        project,
        source_id,
        cancel,
        move |host, source, project, cancel| host.tracker_states(source, project, kind, cancel),
        done,
    );
}

/// Checks an item independently of the current list. Only a confirmed absence yields
/// `Ok(None)`. Call from the UI thread.
pub fn lookup_work(
    project: &str,
    key: &WorkKey,
    cancel: CancelToken,
    done: impl FnOnce(Result<Option<Issue>, String>) + 'static,
) {
    let target = key.target();
    read_tracker(
        project,
        &key.source_id,
        cancel,
        move |host, source, project, cancel| host.lookup_work(source, project, target, cancel),
        done,
    );
}

/// Resolve the project's connection before starting a worker. Like sync, wait for any
/// settings saves already in progress so the tracker sees those values.
fn read_tracker<T: Send + 'static>(
    project_name: &str,
    source_id: &ProjectSourceId,
    cancel: CancelToken,
    read: impl FnOnce(&ModuleHost, &str, &IssueProject, &CancelToken) -> Result<T, HostError>
    + Send
    + 'static,
    done: impl FnOnce(Result<T, String>) + 'static,
) {
    let connection = core().with_untracked(|core| {
        project_settings().with_untracked(|state| {
            let settings = state.project_settings.get(project_name)?;
            let source = settings.sources.get(source_id)?;
            Some((
                issue_project(core, settings)?,
                source.module_source_id.clone(),
            ))
        })
    });
    let Some((project, source)) = connection else {
        done(Err(format!(
            "Source `{}` is unavailable for {project_name}.",
            source_id.as_str()
        )));
        return;
    };
    let slot = module_host_slot();
    let saves = source_saves();
    let panes = crate::module_pages::pane_saves();
    run_in_background(
        "reading a project's tracker",
        move || {
            let host = slot
                .wait(HOST_START_LIMIT, &|| cancel.is_cancelled())
                .map_err(|err| err.to_string())?;
            if let Some(info) = host.issue_source(&source) {
                panes.wait_for(&info.module_id.to_string());
            }
            saves.wait_for(&(project.name.clone(), source.clone()));
            read(&host, &source, &project, &cancel).map_err(|err| host_error(&err))
        },
        move |answer| done(flatten_worker_result(answer)),
    );
}

/// The settings page of the active project's issue source.
pub fn issue_source_page() -> IssueSourcePage {
    state().with(|s| s.page.clone())
}

fn page_untracked() -> IssueSourcePage {
    state().with_untracked(|s| s.page.clone())
}

fn update_page(f: impl FnOnce(&mut IssueSourcePage)) {
    let mut page = page_untracked();
    let before = page.clone();
    f(&mut page);
    if page != before {
        state().update(|s| s.page = page);
    }
}

/// The active project, its module source, and the project as the source sees it (`None` for a
/// project Bruk doesn't keep).
fn active() -> (String, String, Option<IssueProject>) {
    core().with_untracked(|core| {
        project_settings().with_untracked(|state| {
            let settings = state.active_project_settings_clone(core);
            (
                settings.project_name.clone(),
                settings
                    .sources
                    .first()
                    .map(|s| s.module_source_id.clone())
                    .unwrap_or_default(),
                settings
                    .sources
                    .first()
                    .and_then(|_| issue_project(core, &settings)),
            )
        })
    })
}

/// Reads the settings page of the active project's issue source, unless it shows already, is
/// being read, or couldn't be read: the page says why rather than reading it again each time it
/// draws, which the failed read itself has it do. Called each time Issues & intake shows a module
/// source.
pub fn ensure_issue_source_page() {
    let (project, source, _) = active();
    let page = page_untracked();
    if page.is_for(&project, &source)
        && (page.loading || page.schema.is_some() || page.error.is_some())
    {
        return;
    }
    load_issue_source_page();
}

/// Reads the settings page of the active project's issue source from its module again.
pub fn load_issue_source_page() {
    let (project, source, issue_project) = active();
    let fresh = |page: &mut IssueSourcePage| {
        if !page.is_for(&project, &source) {
            *page = IssueSourcePage {
                project: project.clone(),
                source: source.clone(),
                // Counted on, so a read for the page shown before can't pass for a newer one.
                schema_reads: page.schema_reads,
                ..IssueSourcePage::default()
            };
        }
    };
    // Demo Mode's sample projects aren't kept, so their sources have no settings to show.
    let Some(issue_project) = issue_project else {
        update_page(|page| {
            fresh(page);
            page.loading = false;
            page.schema = None;
        });
        return;
    };
    let host = match module_host_slot().state() {
        HostState::Ready(host) => host,
        HostState::Starting => {
            // Whichever project's page started the wait, the one shown reads itself once it ends.
            let waiting = page_untracked().waiting_for_host;
            update_page(|page| {
                fresh(page);
                page.loading = true;
                page.waiting_for_host = true;
            });
            // One wait at a time, for up to [`HOST_START_LIMIT`]: the page reads itself as soon
            // as the host is up.
            if !waiting {
                when_module_host_ready(|started| match started {
                    Err(HostWaitError::TimedOut(limit)) => update_page(|page| {
                        page.waiting_for_host = false;
                        page.loading = false;
                        page.error = Some(format!(
                            "Bruk's modules didn't start within {}s.",
                            limit.as_secs()
                        ));
                    }),
                    _ => {
                        update_page(|page| page.waiting_for_host = false);
                        load_issue_source_page();
                    }
                });
            }
            return;
        }
        HostState::NotRunning | HostState::Failed(_) => {
            update_page(|page| {
                fresh(page);
                page.loading = false;
                page.error = Some(
                    "Bruk's modules aren't running, so this source can't be set up.".to_owned(),
                );
            });
            return;
        }
    };
    let mut read = 0;
    update_page(|page| {
        fresh(page);
        page.loading = true;
        page.error = None;
        page.schema_reads += 1;
        read = page.schema_reads;
    });
    let id = source.clone();
    let project_id = issue_project.id;
    run_in_background(
        "reading an issue source's settings",
        move || {
            (
                host.issue_source_settings_schema(&id, &issue_project),
                host.issue_source_settings(&id, project_id),
            )
        },
        move |answer| {
            let (schema, values) = match answer {
                Ok((schema, values)) => (
                    schema.map_err(|err| err.to_string()),
                    values.map_err(|err| err.to_string()),
                ),
                Err(panicked) => (Err(panicked.to_string()), Err(panicked.to_string())),
            };
            update_page(|page| {
                if !page.is_for(&project, &source) {
                    return;
                }
                page.loading = false;
                // A read started since, after a change was saved, has the newer schema.
                match schema {
                    _ if page.schema_reads != read => {}
                    Ok(schema) => page.schema = Some(schema),
                    Err(err) => {
                        page.schema = None;
                        page.error = Some(sentence(err));
                    }
                }
                match values {
                    Ok(values) => page.values = values,
                    Err(err) => {
                        page.error = Some(format!("Bruk couldn't read the saved settings: {err}"));
                    }
                }
            });
        },
    );
}

/// Reads the settings page's schema again when the page shows a source of `module`, after the
/// module's pane in Settings › Modules was saved: a source's page can say what a field left blank
/// gets from the pane (It's a Plan's *Blank uses …*), or offer what the pane's key reaches, so a
/// change there shows on the page at once.
pub(crate) fn reload_issue_source_schema_of(module: &str) {
    let page = page_untracked();
    let from_module = issue_sources_untracked().iter().any(|info| {
        info.module_id.as_str() == module && info.descriptor.id.as_str() == page.source
    });
    if from_module {
        reload_issue_source_schema();
    }
}

/// Reads the schema of the page that shows again, as the source draws it from what is saved now:
/// after a change on the page or on its module's pane, since a field can follow the others (It's a
/// Plan's projects, listed with the server and key above them). Only the schema is read, so values
/// on their way to being saved stay as they are, and only the newest read shows.
fn reload_issue_source_schema() {
    let page = page_untracked();
    // A page not read yet reads its schema as it's shown.
    if page.schema.is_none() {
        return;
    }
    let (project, source, Some(issue_project)) = active() else {
        return;
    };
    if !page.is_for(&project, &source) {
        return;
    }
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let mut read = 0;
    update_page(|page| {
        page.schema_reads += 1;
        read = page.schema_reads;
    });
    let id = source.clone();
    run_in_background(
        "reading an issue source's settings again",
        move || host.issue_source_settings_schema(&id, &issue_project),
        move |answer| {
            let schema = match answer {
                Ok(schema) => schema.map_err(|err| err.to_string()),
                Err(panicked) => Err(panicked.to_string()),
            };
            update_page(|page| {
                if !page.is_for(&project, &source) || page.schema_reads != read {
                    return;
                }
                match schema {
                    Ok(schema) => page.schema = Some(schema),
                    Err(err) => page.error = Some(sentence(err)),
                }
            });
        },
    );
}

fn sentence(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_lowercase() => first.to_uppercase().chain(chars).collect(),
        _ => text,
    }
}

/// This Bruk's saves of each project's source settings, by project and source.
#[derive(Clone, Default)]
struct SourceSaves(Arc<SettingsSaves<(String, String)>>);

/// This Bruk's saves of source settings: a sync started right after a change waits for the
/// change's save ([`SettingsSaves::wait_for`]), on its worker thread. Call it on the UI thread.
pub(crate) fn source_saves() -> Arc<SettingsSaves<(String, String)>> {
    global::<SourceSaves>().with_untracked(|saves| Arc::clone(&saves.0))
}

/// Sets one field on the settings page of the active project's issue source, or clears it back
/// to its default (`None`), and saves the page through the host, then reads the page's schema
/// again for what the change shows. Changing them leaves the source to be verified again with
/// *Test & Sync*.
pub fn set_issue_source_setting(field_id: &str, value: Option<Value>) {
    let (project, source, Some(issue_project)) = active() else {
        return;
    };
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let page = page_untracked();
    if !page.is_for(&project, &source) {
        return;
    }
    let Some(schema) = page.schema.as_ref() else {
        return;
    };
    if schema.field(field_id).is_none() {
        return;
    }
    let mut values = page.values.clone();
    match value {
        Some(value) => values.insert(field_id.to_owned(), value),
        None => values.remove(field_id),
    };
    let problems: Vec<FieldProblem> = schema
        .check_values(&values)
        .into_iter()
        .filter(|problem| problem.field == field_id)
        .collect();
    if !problems.is_empty() {
        update_page(|page| {
            page.problems.retain(|problem| problem.field != field_id);
            page.problems.extend(problems);
        });
        return;
    }
    let previous = page.values.clone();
    update_page(|page| {
        page.problems.retain(|problem| problem.field != field_id);
        page.values = values.clone();
        page.error = None;
    });
    let key = (project.clone(), source.clone());
    let saves = source_saves();
    saves.queue(key.clone(), values);
    run_in_background(
        "saving an issue source's setting",
        move || {
            saves.save_newest(&key, |values| {
                host.save_issue_source_settings(&key.1, &issue_project, values)
            })
        },
        move |saved| {
            let saved = match saved {
                Ok(saved) => saved.map_err(|err| match err {
                    HostError::InvalidSettings(problems) => Ok(problems),
                    other => Err(other.to_string()),
                }),
                Err(panicked) => Err(Err(panicked.to_string())),
            };
            let ok = saved.is_ok();
            update_page(|page| {
                if !page.is_for(&project, &source) {
                    return;
                }
                match saved {
                    Ok(()) => {}
                    Err(Ok(problems)) => {
                        // What the source refused isn't saved: show what is.
                        page.values = previous;
                        page.problems = problems;
                    }
                    Err(Err(err)) => {
                        page.values = previous;
                        page.error = Some(format!("Bruk couldn't save the settings: {err}"));
                    }
                }
            });
            if ok {
                crate::project_settings::mark_issue_source_unverified(&project, &source);
                reload_issue_source_schema();
            }
        },
    );
}

/// What Bruk kept itself of each project's GitHub Issues setup before the source was a module:
/// the repository and sign-in, for the GitHub module's settings of each project that uses it.
pub(crate) fn github_settings_to_move(core: &Core) -> Vec<(u64, SettingsMap)> {
    use factory_module_github::settings as github;
    if core.demo_mode {
        return Vec::new();
    }
    project_settings().with_untracked(|state| {
        state
            .project_settings
            .values()
            .filter(|settings| settings.sources.by_module(GITHUB_ISSUE_SOURCE).is_some())
            .filter_map(|settings| {
                let id = core.project_id_by_name(&settings.project_name)?;
                let mut values = SettingsMap::new();
                if !settings.github_repo.trim().is_empty() {
                    values.insert(
                        github::REPOSITORY.to_owned(),
                        Value::String(settings.github_repo.trim().to_owned()),
                    );
                }
                match settings.github_auth_mode {
                    IssueSourceAuthMode::GitHubCli => {
                        values.insert(
                            github::SIGN_IN.to_owned(),
                            Value::String(github::SIGN_IN_GH_CLI.to_owned()),
                        );
                    }
                    IssueSourceAuthMode::PersonalToken => {
                        values.insert(
                            github::SIGN_IN.to_owned(),
                            Value::String(github::SIGN_IN_TOKEN.to_owned()),
                        );
                        if let Some(pat) = &settings.github_pat_id {
                            values.insert(github::TOKEN.to_owned(), Value::String(pat.to_string()));
                        }
                    }
                }
                Some((id, values))
            })
            .collect()
    })
}

/// Stores what [`github_settings_to_move`] found as the GitHub module's settings of each project
/// that has none yet, on the host's thread as it starts.
pub(crate) fn move_github_settings(host: &ModuleHost, settings: Vec<(u64, SettingsMap)>) {
    for (project, values) in settings {
        match host.seed_issue_source_settings(GITHUB_ISSUE_SOURCE, project, &values) {
            Ok(true) => log::info!(
                target: "bruk::modules",
                "issue_source.settings_moved source={GITHUB_ISSUE_SOURCE} project_id={project}"
            ),
            Ok(false) => {}
            Err(err) => log::warn!(
                target: "bruk::modules",
                "issue_source.settings_move_failed source={GITHUB_ISSUE_SOURCE} project_id={project} error={err}"
            ),
        }
    }
}

/// A host error as a sentence for Project Settings and the Work Queue.
pub(crate) fn host_error(err: &HostError) -> String {
    sentence(err.to_string())
}
