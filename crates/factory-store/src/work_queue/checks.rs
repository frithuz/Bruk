//! Each enabled source that has synced successfully checks at launch, then one project
//! interval after its own last attempt ends. A manual sync or test delays only that
//! source's next check. Background checks leave the status line alone.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use factory_config::ProjectSettings;
use factory_github::NextIssueCheck;
use factory_modules::HostState;
use nsh_core::prelude::*;

use crate::host::{module_host_ready, module_host_slot};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::state::{Core, core};
use crate::work_queue::source::{SyncKey, SyncKind, sync_source};
use crate::work_queue::{Queues, queues};

/// How often Bruk looks for projects due a check, which also moves on how long the Work Queue says
/// there is until one.
const CHECK_TICK: Duration = Duration::from_secs(15);

/// When each source's syncs last ended, and the time as of Bruk's last look.
#[derive(Clone, Default)]
pub(crate) struct IssueChecks {
    /// When each source's last sync ended, by project and source. A source with none is due a check at once.
    last_ended: BTreeMap<SyncKey, Instant>,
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
    /// When source `key`'s next check is due, checking every `interval`: that long after its
    /// last sync ended, or `None`, at once, when it hasn't synced since Bruk started.
    pub(crate) fn next_due(&self, key: &SyncKey, interval: Duration) -> Option<Instant> {
        self.last_ended.get(key).map(|ended| *ended + interval)
    }

    /// Whether source `key`, checking every `interval`, is due a check at `now`.
    pub(crate) fn is_due(&self, key: &SyncKey, interval: Duration, now: Instant) -> bool {
        self.next_due(key, interval).is_none_or(|due| due <= now)
    }

    /// Notes that one of source `key`'s syncs ended at `at`, however it went: its next
    /// check comes an interval after.
    pub(crate) fn note_sync_ended(&mut self, key: &SyncKey, at: Instant) {
        self.last_ended.insert(key.clone(), at);
    }

    /// When source `key`, checking every `interval`, is checked next, as of `now`:
    /// `syncing` is whether one of its syncs runs.
    pub(crate) fn next_check(
        &self,
        key: &SyncKey,
        interval: Duration,
        syncing: bool,
        now: Instant,
    ) -> NextIssueCheck {
        if syncing {
            return NextIssueCheck::Running;
        }
        let due = self.next_due(key, interval).unwrap_or(now);
        NextIssueCheck::In(due.saturating_duration_since(now))
    }
}

/// Only the source currently in flight is excluded, even inside one project.
pub(crate) fn sources_due(
    checks: &IssueChecks,
    sources: impl IntoIterator<Item = (SyncKey, Duration)>,
    syncing: &BTreeSet<SyncKey>,
    now: Instant,
) -> Vec<SyncKey> {
    sources
        .into_iter()
        .filter(|(key, interval)| !syncing.contains(key) && checks.is_due(key, *interval, now))
        .map(|(key, _)| key)
        .collect()
}

fn scheduled_sources<'a>(
    core: &Core,
    settings: &'a ProjectSettings,
) -> impl Iterator<Item = SyncKey> + 'a {
    let checking = !core.demo_mode
        && settings.checks_issues_by_itself()
        && core.project_id_by_name(&settings.project_name).is_some();
    settings
        .sources
        .iter()
        .filter(move |source| {
            checking
                && source.settings.last_synced_at.is_some()
                && super::source_available(settings, source)
        })
        .map(|source| SyncKey::new(&settings.project_name, &source.id))
}

fn due_sources(
    core: &Core,
    settings: &ProjectSettingsState,
    queues: &Queues,
    checks: &IssueChecks,
    now: Instant,
) -> Vec<SyncKey> {
    let checking = settings.project_settings.values().flat_map(|project| {
        let interval = project.issue_check_interval();
        scheduled_sources(core, project).map(move |key| (key, interval))
    });
    sources_due(checks, checking, &queues.syncing, now)
}

pub(crate) fn note_sync_ended(key: &SyncKey) {
    let now = nsh_core::time::now();
    issue_checks().update(|checks| {
        checks.note_sync_ended(key, now);
        checks.now = Some(now);
    });
}

/// Show the earliest scheduled check across the selected project's sources.
pub(crate) fn selected_project_next_check() -> NextIssueCheck {
    core().with(|core| {
        project_settings().with(|settings| {
            queues().with(|queues| {
                issue_checks().with(|checks| {
                    let project = core.selected_project_name();
                    let Some(settings) = settings.project_settings.get(&project) else {
                        return NextIssueCheck::NotScheduled;
                    };
                    let now = checks.now.unwrap_or_else(nsh_core::time::now);
                    scheduled_sources(core, settings)
                        .map(|key| {
                            checks.next_check(
                                &key,
                                settings.issue_check_interval(),
                                queues.syncing.contains(&key),
                                now,
                            )
                        })
                        .min_by_key(|next| match next {
                            NextIssueCheck::Running => None,
                            NextIssueCheck::In(wait) => Some(*wait),
                            NextIssueCheck::NotScheduled => Some(Duration::MAX),
                        })
                        .unwrap_or(NextIssueCheck::NotScheduled)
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
fn check_due_sources() -> NextLook {
    if crate::pause::blocked() {
        return NextLook::After(CHECK_TICK);
    }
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
                    .with_untracked(|checks| due_sources(core, settings, queues, checks, now))
            })
        })
    });
    issue_checks().update(|checks| checks.now = Some(now));
    for key in due {
        log::info!(target: "bruk::work_queue", "work_queue.check.due key={key:?}");
        sync_source(key, SyncKind::Check);
    }
    NextLook::After(CHECK_TICK)
}

/// Checks each project's issue source for new issues when it's due, from launch on. Call it once,
/// from inside the window.
pub fn watch_issue_checks() {
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                match check_due_sources() {
                    NextLook::After(wait) => timer(wait).await,
                    // Started or not, the next look finds where the modules stand.
                    NextLook::OnceModulesStart => drop(module_host_ready().await),
                }
            }
        });
    });
}
