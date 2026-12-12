//! Checking each project's issue source for new issues by itself (BRUK-141). Every project that
//! checks by itself ([`project_checks_issues`]: its issues have synced, its source's module is on
//! and it isn't archived) syncs once modules have started at launch, then every N minutes ("Check
//! for new issues every N minutes" under Project Settings › Issues & intake), in the background and
//! whichever project is selected. Sync stays, for checking now.
//!
//! One project's syncs never overlap: a check waits while one of the project's syncs runs, Sync's
//! and Test & Sync's included, and the next comes N minutes after the last one ended, whether it
//! worked or not, so a sync that fails tries again at the next check. A check says nothing on the
//! status line: what it found shows in the project's settings and Work Queue, and it starts
//! matching work as Sync does.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use factory_config::ProjectSettings;
use factory_github::NextIssueCheck;
use factory_modules::HostState;
use nsh_core::prelude::*;

use crate::host::{module_host_ready, module_host_slot};
use crate::issue_sources::issue_source_unavailable;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::state::{Core, core};
use crate::work_queue::source::{SyncKind, sync_project_issues};
use crate::work_queue::{Queues, queues};

/// How often Bruk looks for projects due a check, which also moves on how long the Work Queue says
/// there is until one.
const CHECK_TICK: Duration = Duration::from_secs(15);

/// When each project's syncs last ended, and the time as of Bruk's last look.
#[derive(Clone, Default)]
pub(crate) struct IssueChecks {
    /// When each project's last sync ended, by name. A project with none is due a check at once.
    last_ended: BTreeMap<String, Instant>,
    /// Now, as of the last look: what says how long until a check reads it, so it moves on.
    now: Option<Instant>,
}

/// The signal that holds [`IssueChecks`].
fn issue_checks() -> Signal<IssueChecks> {
    global::<IssueChecks>()
}

/// Forgets when projects' issues were last checked, for a reset.
pub(crate) fn forget_everything() {
    issue_checks().set(IssueChecks::default());
}

impl IssueChecks {
    /// When project `project`'s next check is due, checking every `interval`: that long after its
    /// last sync ended, or `None`, at once, when it hasn't synced since Bruk started.
    pub(crate) fn next_due(&self, project: &str, interval: Duration) -> Option<Instant> {
        self.last_ended.get(project).map(|ended| *ended + interval)
    }

    /// Whether project `project`, checking every `interval`, is due a check at `now`.
    pub(crate) fn is_due(&self, project: &str, interval: Duration, now: Instant) -> bool {
        self.next_due(project, interval)
            .is_none_or(|due| due <= now)
    }

    /// Notes that one of project `project`'s syncs ended at `at`, however it went: its next
    /// check comes an interval after.
    pub(crate) fn note_sync_ended(&mut self, project: &str, at: Instant) {
        self.last_ended.insert(project.to_owned(), at);
    }

    /// When project `project`, checking every `interval`, is checked next, as of `now`:
    /// `syncing` is whether one of its syncs runs.
    pub(crate) fn next_check(
        &self,
        project: &str,
        interval: Duration,
        syncing: bool,
        now: Instant,
    ) -> NextIssueCheck {
        if syncing {
            return NextIssueCheck::Running;
        }
        let due = self.next_due(project, interval).unwrap_or(now);
        NextIssueCheck::In(due.saturating_duration_since(now))
    }
}

/// The projects of `projects`, each with how often it checks, due a check at `now`, leaving out
/// those one of whose syncs runs, so a project's syncs never overlap.
pub(crate) fn projects_due<'a>(
    checks: &IssueChecks,
    projects: impl IntoIterator<Item = (&'a str, Duration)>,
    syncing: &BTreeSet<String>,
    now: Instant,
) -> Vec<String> {
    projects
        .into_iter()
        .filter(|(project, _)| !syncing.contains(*project))
        .filter(|(project, interval)| checks.is_due(project, *interval, now))
        .map(|(project, _)| project.to_owned())
        .collect()
}

/// Whether Bruk checks project `settings`'s issue source for new issues by itself: its issues
/// have synced, it isn't archived, Bruk keeps it (Demo Mode's samples never sync), and the module
/// its source comes from is on.
pub(crate) fn project_checks_issues(core: &Core, settings: &ProjectSettings) -> bool {
    !core.demo_mode
        && settings.checks_issues_by_itself()
        && core.project_id_by_name(&settings.project_name).is_some()
        && settings
            .issue_source()
            .is_some_and(|source| issue_source_unavailable(&source).is_none())
}

/// The projects due a check now.
fn due_projects(
    core: &Core,
    settings: &ProjectSettingsState,
    queues: &Queues,
    checks: &IssueChecks,
    now: Instant,
) -> Vec<String> {
    let checking = settings
        .project_settings
        .values()
        .filter(|project| project_checks_issues(core, project))
        .map(|project| {
            (
                project.project_name.as_str(),
                project.issue_check_interval(),
            )
        });
    projects_due(checks, checking, &queues.syncing, now)
}

/// Notes that one of project `project`'s syncs just ended.
pub(crate) fn note_sync_ended(project: &str) {
    let now = nsh_core::time::now();
    issue_checks().update(|checks| {
        checks.note_sync_ended(project, now);
        checks.now = Some(now);
    });
}

/// When the selected project's issue source is checked next, for when its queued issues start:
/// not at all when it doesn't check by itself.
pub(crate) fn selected_project_next_check() -> NextIssueCheck {
    core().with(|core| {
        project_settings().with(|settings| {
            queues().with(|queues| {
                issue_checks().with(|checks| {
                    let project = core.selected_project_name();
                    let Some(project_settings) = settings.project_settings.get(&project) else {
                        return NextIssueCheck::NotScheduled;
                    };
                    if !project_checks_issues(core, project_settings) {
                        return NextIssueCheck::NotScheduled;
                    }
                    let now = checks.now.unwrap_or_else(nsh_core::time::now);
                    checks.next_check(
                        &project,
                        project_settings.issue_check_interval(),
                        queues.syncing.contains(&project),
                        now,
                    )
                })
            })
        })
    })
}

/// When Bruk looks for projects due a check again.
enum NextLook {
    /// After this long.
    After(Duration),
    /// As soon as its modules have started (or can't), so the checks at launch come once they
    /// have.
    OnceModulesStart,
}

/// Starts the projects' checks for new issues that are due, and says when to look again.
fn check_due_projects() -> NextLook {
    match module_host_slot().state() {
        HostState::Ready(_) => {}
        HostState::Starting => return NextLook::OnceModulesStart,
        // No source can sync without modules.
        HostState::NotRunning | HostState::Failed(_) => return NextLook::After(CHECK_TICK),
    }
    let now = nsh_core::time::now();
    let due = core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            queues().with_untracked(|queues| {
                issue_checks()
                    .with_untracked(|checks| due_projects(core, settings, queues, checks, now))
            })
        })
    });
    issue_checks().update(|checks| checks.now = Some(now));
    for project in due {
        log::info!(target: "bruk::work_queue", "work_queue.check.due project={project:?}");
        sync_project_issues(&project, SyncKind::Check);
    }
    NextLook::After(CHECK_TICK)
}

/// Checks each project's issue source for new issues when it's due, from launch on. Call it once,
/// from inside the window.
pub fn watch_issue_checks() {
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                match check_due_projects() {
                    NextLook::After(wait) => timer(wait).await,
                    // Started or not, the next look finds where the modules stand.
                    NextLook::OnceModulesStart => drop(module_host_ready().await),
                }
            }
        });
    });
}
