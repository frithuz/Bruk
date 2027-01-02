//! Workflow runs held before a step (BRUK-105): frozen, because a step they will definitely reach
//! uses an agent or model that can't be reached, or waiting for that step's agent to be signed in
//! (or installed) again.
//!
//! A run stops before its next step as soon as a step it will definitely reach can't run
//! (BRUK-169), instead of failing when it gets there: the runner looks before each step at which agents and models can't
//! run ([`factory_runner_api::RunAccess`]), which [`watch_run_access`] keeps up to date for every run
//! still going, from the same reading of Bruk's settings a chat is frozen by
//! ([`Core::chat_lock`]), except that a sign-out a session or turn found counts only once the
//! agent's check confirms it ([`Core::step_lock`]). A run that would stop before its first step
//! doesn't start at all.
//!
//! A held run keeps its finished steps, their outputs and its worktree, saved with its record
//! ([`HeldRunRecord`]), and shows in the run view (naming the step it stopped before and what
//! can't be reached), among its workflow's recent runs, in the sidebar and in an Inbox item. It
//! doesn't go on by itself: once everything it needs is reachable again, Resume goes on from the
//! step it stopped before. Restart Fresh starts a new run of the same workflow for the same issue
//! (or task) and stops this one; Stop Run ends it. While an agent it needs is signed out, only
//! signing in (and Stop Run) is offered. While Bruk starts its modules, nothing is held for their
//! sake: runs wait for them, as they always have.
//!
//! A run whose agent step went quiet for the project's step timeout (BRUK-116) is held the same
//! way, as timed out at that step: its banner and Inbox item say how long the step was quiet, and
//! which subagents had gone quiet too while its agent waited for them (BRUK-123), and it offers
//! Retry Step, which runs that step again, and Stop Run.
//!
//! So is a run whose agent step found its agent signed out (BRUK-117), as needing sign-in at that
//! step: the agent counts as signed out at once and is checked again
//! ([`agent_found_signed_out`](crate::agent_pages::agent_found_signed_out)), and once its check
//! no longer says so, Retry Step runs the step again. Until then only signing in and Stop Run are
//! offered. Other runs still going stop for it only once the check confirms it (BRUK-125), so a
//! finding the check overturns holds no run but that one. A check that can't tell whether the
//! login works (Claude through Amazon Bedrock or Google Vertex AI) overturns nothing (BRUK-157):
//! the banner says the sign-in was refused and what to do, as the agent's module puts it, and
//! offers Retry Step (or Resume), which lets the agent be tried again.
//!
//! And a run whose read-only step moved its checkout in a way Bruk doesn't undo (BRUK-131):
//! another branch checked out, or the branch's history rewritten. It's frozen at that step, its
//! banner and Inbox item say what moved, and it offers Retry Step, for once people have put the
//! checkout back, and Stop Run.
//!
//! And a run whose agent step changed the agents' settings, hooks or rules (BRUK-154), before its
//! next agent step: its banner names the step and the files and shows how they changed, its Inbox
//! item says so, and it offers Keep, which goes on with the change, Undo, which puts those files
//! back as they were before that step and then goes on, and Stop Run, which leaves them as they
//! are. Keep and Undo are offered once nothing else holds it. A change a step made in the copy a
//! parallel block's writing lane works in names the lane, and Keep and Undo act on that copy
//! (BRUK-176). A run held for an agent or model instead, while such a change waits, asks about the
//! change once the agent is back when the step it is held before would load it, and else says that
//! it waits and offers Resume. Restart Fresh isn't offered while any change waits (BRUK-924).
//!
//! And a run whose parallel block's lanes changed files in ways that conflict, at the block's end
//! (BRUK-176): its banner names the files and the lanes, and offers Keep <lane>'s version for each
//! lane that changed one, which puts that lane's version of the files it changed in place, then
//! goes on; Resume, once people have resolved the conflicts themselves; and Stop Run. Resume with
//! conflict markers still in a file holds it again, for the files that still have them.

mod settings;
pub(crate) use settings::Settlement;
use settings::settings_message;
pub use settings::{keep_held_run_settings, undo_held_run_settings};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use factory_config::{AttentionRequest, AttentionRequestBody, AttentionRequestKind, RunHeldDetail};
use factory_github::QueueRunOutcome;
use factory_modules::subagents::quiet_cause;
use factory_runner_api::{AgentHold, GateDecision, RunnerEvent, apply_runner_event_to_view_data};
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_types::{
    AgentProviderId, DiffFileChange, ProjectId, ProviderLabel, WorkKey, current_unix_seconds,
    default_provider,
};
use factory_workflows::{
    AgentStepRef, HeldRunRecord, RecentRunStatus, RunExecutionState, StepAgent, WorkflowRecentRun,
};
use nsh_core::prelude::*;

use crate::accounts::{AccountChoices, policy_problem};
use crate::agent_pages::{refresh_account_status, settle_kept_account_sign_out};
use crate::chats::access::{ChatLock, ChatLockAction, FrozenChat, SignInNeeded};
use crate::in_flight::work_in_flight;
use crate::inbox::setup::{close_notifications, post_mcp_notifications};
use crate::inbox::{Inbox, inbox};
use crate::jobs::spawn_blocking_task;
use crate::project_settings::project_settings;
use crate::runs::cleanup::{RunCheckout, run_worktree_goes};
use crate::runs::history;
use crate::runs::registry::{QueueItem, runner_registry};
use crate::runs::spawn::{
    RunInputs, clean_up_finished_run_worktree, held_run_start, resume_run, spawn_real_workflow_run,
};
use crate::runs::view::{RunViews, run_views};
use crate::runs::work::run_name;
use crate::shell::{ActiveView, set_status_message, shell};
use crate::state::{AppStateMut, Core, core, update_app_state};
use crate::work_queue::source::spawn_working_label_update;
use crate::workflows_overview::Workflows;
use factory_workflows::run_accounts::RunAccounts;

/// A run held before a step.
#[derive(Clone, Debug)]
pub(crate) struct HeldRun {
    /// Its record as saved: its view, when it started, what it has used so far.
    pub(crate) saved: PersistedWorkflowRun,
    /// What it keeps to go on from where it stopped, or to start again.
    pub(crate) record: HeldRunRecord,
    /// Its checkpoint has a change to the agents' settings waiting that `record` lacks, or can't be
    /// read to say that it hasn't: no fresh run is offered then either (BRUK-924).
    pub(crate) checkpoint_waits: bool,
}

impl HeldRun {
    /// Only a queue item still linked to this run belongs to it. A manual run
    /// can have a work key too, and a later run may have taken over the item.
    pub(crate) fn queue_key(&self, queue: &factory_github::ProjectWorkQueue) -> Option<WorkKey> {
        let key = self.record.work_key.as_ref()?;
        (queue.work_item(key)?.run_number == Some(self.saved.run_number)).then(|| key.clone())
    }

    /// The first step it would definitely reach that can't run now, with why, as Bruk's settings
    /// say.
    fn locked_step(&self, core: &Core) -> Option<(AgentStepRef, ChatLock)> {
        if self.record.ahead.is_empty() {
            return None;
        }
        // Discovery builds the held-run index before the desktop installs
        // project settings. The live banner reads policy reactively, and
        // resume always checks it again before dispatch.
        let check = |settings: Option<&factory_config::ProjectSettings>| {
            self.record.ahead.iter().find_map(|step| {
                let provider = &step.agent.provider;
                let id = self.account_id(provider).unwrap_or_default();
                let lock = if let Some(accounts) = &self.saved.view.accounts {
                    core.bound_lock(&id, accounts.automatic, settings, &step.agent, true)
                } else if !core
                    .preferences
                    .agent_accounts()
                    .iter()
                    .any(|a| &a.provider == provider)
                {
                    Some(ChatLock::Frozen(FrozenChat::NotAdded(provider.clone())))
                } else {
                    core.bound_lock(
                        &id,
                        settings.is_some() && self.saved.work_key.is_some(),
                        settings,
                        &step.agent,
                        true,
                    )
                };
                lock.map(|lock| (step.clone(), lock))
            })
        };
        match try_global::<crate::project_settings::ProjectSettingsState>() {
            Some(state) => state.with(|s| check(s.project_settings.get(&self.saved.project_name))),
            None => check(None),
        }
    }

    /// Lets the agents of the steps ahead be tried again whose sign-out a step or chat found and
    /// their check couldn't settle (BRUK-157), as the run goes on: Retry Step, Resume, Keep or
    /// Undo.
    fn try_kept_sign_outs_again(&self) {
        let kept: BTreeSet<String> = core().with_untracked(|core| {
            self.record
                .ahead
                .iter()
                .filter_map(|step| self.account_id(&step.agent.provider))
                .filter(|id| core.account_sign_out_kept(id))
                .collect()
        });
        for provider in &kept {
            settle_kept_account_sign_out(provider);
        }
    }

    /// Show an access problem first. Once it's resolved, the run may still need a settings decision.
    pub(crate) fn live_state(&self, core: &Core) -> RunExecutionState {
        match self.locked_step(core) {
            Some((_, lock)) => lock_state(&lock),
            None if self.needs_settings_review() => RunExecutionState::SettingsChanged,
            None => self.access_restored_state(),
        }
    }

    // A saved sign-in hold remains frozen until Resume or Retry Step. Once
    // access returns, the old label would ask for another sign-in.
    fn access_restored_state(&self) -> RunExecutionState {
        match self.saved.status {
            RunExecutionState::NeedsSignIn => RunExecutionState::Frozen,
            state => state,
        }
    }

    fn resume_message(&self, offer_restart: bool) -> String {
        let before = &self.record.before_step.title;
        let started = self.record.resume.is_some();
        let or_restart = |restart| if offer_restart { restart } else { "" };
        let resumes = if AgentHold::is_session_model(&self.saved.summary) {
            // The account's models don't show what the session found (BRUK-909).
            format!(
                "{}. Resume tries step '{before}' again{}.",
                self.saved.summary,
                or_restart(", or restart it fresh with a model its agent offers")
            )
        } else if AgentHold::is_session_not_reopened(&self.saved.summary) {
            format!(
                "{}. Resume tries again and keeps the step's session{}.",
                self.saved.summary,
                or_restart(", or restart the run fresh")
            )
        } else if started {
            format!(
                "Everything this run needs is reachable again. Resume to go on from step '{before}'{}.",
                or_restart(", or restart it fresh")
            )
        } else {
            format!(
                "Everything this run needs is reachable again. Resume to start it{}.",
                or_restart(", or restart it fresh")
            )
        };
        self.with_waiting_settings(resumes)
    }

    /// The action available now can differ from the one recorded at the
    /// hold. Read it without building a diff or changing the saved history.
    pub(crate) fn live_summary(&self, core: &Core) -> Option<String> {
        let at = self.held_at();
        if !matches!(
            at,
            HeldAt::Before | HeldAt::SettingsChanged | HeldAt::SignedOut
        ) || self.saved.status == RunExecutionState::Paused
        {
            return None;
        }
        if let Some((step, lock)) = self.locked_step(core) {
            return Some(self.locked_message(&step.title, &lock));
        }
        if at == HeldAt::SignedOut {
            return Some(self.retry_message());
        }
        if let Some(change) = self.reviewed_settings() {
            return Some(format!(
                "{}. Choose Keep or Undo before step '{}'.",
                change.cause(),
                self.record.before_step.title
            ));
        }
        Some(self.resume_message(false))
    }

    fn retry_message(&self) -> String {
        let before = &self.record.before_step.title;
        format!(
            "Everything this run needs is reachable again. Retry Step runs step '{before}' again, and the steps before it keep their work."
        )
    }

    /// Whether it timed out at its step, rather than stopping before it (BRUK-116).
    fn timed_out(&self) -> bool {
        self.record.quiet_secs.is_some()
    }

    /// Where it is held: before its step, or at it, which going on runs again (Retry Step).
    fn held_at(&self) -> HeldAt {
        if self.record.checkout_attempts.is_some() {
            HeldAt::Checkout
        } else if self.record.merge_conflict.is_some() {
            HeldAt::MergeConflict
        } else if self.timed_out() {
            HeldAt::TimedOut
        } else if self.record.signed_out {
            HeldAt::SignedOut
        } else if self.record.moved.is_some() {
            HeldAt::Moved
        } else if self.record.settings_changed {
            HeldAt::SettingsChanged
        } else {
            HeldAt::Before
        }
    }

    /// Why it can't go on while step `step` can't run for `lock`, and what gives it back, without
    /// suggesting a fresh run while a change to the agents' settings waits.
    fn locked_message(&self, step: &str, lock: &ChatLock) -> String {
        let held_at = match self.held_at() {
            HeldAt::Before if self.settings_wait() => HeldAt::SettingsChanged,
            held_at => held_at,
        };
        held_message(&self.record.before_step.title, step, lock, held_at)
    }

    /// The agent of the step it is held at or before, as people read it.
    fn agent_label(&self) -> String {
        self.record.ahead.first().map_or_else(
            || "its agent".to_owned(),
            |step| step.agent.provider.label(),
        )
    }

    /// What the run view says of it and offers.
    pub(crate) fn banner(&self, core: &Core) -> HeldRunBanner {
        let before = &self.record.before_step.title;
        let held_at = self.held_at();
        let retries_step = held_at.retries_step();
        let settings_wait = self.settings_wait();
        let review = self.reviewed_settings();
        if held_at == HeldAt::Checkout {
            return HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.saved.status,
                message: format!(
                    "{} After fixing the problem, choose Retry Checkout to fetch both branches again.{}",
                    self.saved.summary,
                    if settings_wait {
                        ""
                    } else {
                        " If the worktree path is occupied, save its files and choose Restart Fresh for a new path."
                    }
                ),
                action: None,
                can_resume: true,
                offers_restart_fresh: !settings_wait,
                retries_checkout: true,
                retries_step: false,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            };
        }
        // A merge conflict waits for people whatever else does: once it's resolved, the run holds
        // again before a step that can't run.
        if let Some(conflict) = &self.record.merge_conflict {
            return HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.saved.status,
                message: conflict_message(conflict),
                action: None,
                can_resume: true,
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: false,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: conflict
                    .lanes_in_conflict()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            };
        }
        match self.locked_step(core) {
            None if self.saved.status == RunExecutionState::Paused => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.saved.status,
                message: self
                    .saved
                    .view
                    .output_warning()
                    .unwrap_or_else(|| self.saved.summary.clone()),
                action: None,
                can_resume: true,
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: false,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
            None if let Some(quiet_secs) = self.record.quiet_secs => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.saved.status,
                message: format!(
                    "Step '{before}' timed out: {}, so Bruk stopped the step. Retry Step runs it again, and the steps before it keep their work.",
                    quiet_cause(
                        &self.agent_label(),
                        std::time::Duration::from_secs(quiet_secs),
                        &self.record.quiet_subagents
                    )
                ),
                action: None,
                can_resume: true,
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: true,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
            None if let Some(moved) = &self.record.moved => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.saved.status,
                message: format!(
                    "Step '{before}' is read-only, but {} {moved}, which Bruk doesn't undo. Put the checkout back as it was, then Retry Step runs the step again, and the steps before it keep their work.",
                    self.agent_label()
                ),
                action: None,
                can_resume: true,
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: true,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
            None if held_at == HeldAt::SignedOut => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.access_restored_state(),
                message: self.retry_message(),
                action: None,
                can_resume: true,
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: true,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
            None if let Some(pending) = review => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: RunExecutionState::SettingsChanged,
                message: settings_message(before, pending),
                action: None,
                can_resume: false,
                // A fresh run in the same checkout would load the change too.
                offers_restart_fresh: false,
                retries_checkout: false,
                retries_step: false,
                settings_diffs: pending.change.diffs(),
                offers_keep_or_undo: true,
                keep_lane_versions: Vec::new(),
            },
            None => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: self.access_restored_state(),
                message: self.resume_message(!settings_wait),
                action: None,
                can_resume: true,
                offers_restart_fresh: !settings_wait,
                retries_checkout: false,
                retries_step: false,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
            // A sign-out a step or chat found that the agent's check can't verify stands until
            // people try again, which Retry Step (or Resume) is (BRUK-157).
            Some((step, lock)) if lock.is_refused() && review.is_none() => {
                let message = self.locked_message(&step.title, &lock);
                HeldRunBanner {
                    run_id: self.saved.id.clone(),
                    state: lock_state(&lock),
                    message: if retries_step {
                        message
                    } else {
                        self.with_waiting_settings(message)
                    },
                    action: None,
                    can_resume: true,
                    offers_restart_fresh: !retries_step && !settings_wait,
                    retries_checkout: false,
                    retries_step,
                    settings_diffs: Vec::new(),
                    offers_keep_or_undo: false,
                    keep_lane_versions: Vec::new(),
                }
            }
            Some((step, lock)) => HeldRunBanner {
                run_id: self.saved.id.clone(),
                state: lock_state(&lock),
                message: self.locked_message(&step.title, &lock),
                action: lock.action(),
                can_resume: false,
                // A run held at its step offers Retry Step and Stop Run only, and one with a
                // change to the agents' settings waiting doesn't start fresh either.
                offers_restart_fresh: !retries_step && !settings_wait && lock.offers_start_fresh(),
                retries_checkout: false,
                retries_step,
                settings_diffs: Vec::new(),
                offers_keep_or_undo: false,
                keep_lane_versions: Vec::new(),
            },
        }
    }

    /// The agent to check again as the run opens, when what holds it comes from the agent's last
    /// check (signed out, not installed, a model it no longer listed), which may be out of date.
    fn agent_to_check_again(&self, core: &Core) -> Option<String> {
        let (_, lock) = self.locked_step(core)?;
        self.account_id(lock.agent_to_check_again()?)
    }

    fn account_id(&self, provider: &AgentProviderId) -> Option<String> {
        match &self.saved.view.accounts {
            Some(accounts) => accounts.selected(provider).map(|a| a.id.clone()),
            None => Some(provider.as_str().to_owned()),
        }
    }

    /// Its Inbox item.
    fn attention_request(&self) -> AttentionRequest {
        let run = &self.saved;
        let state = run.status.label();
        let title = match self.held_at() {
            HeldAt::Checkout => format!("Run #{} needs a pull request checkout", run.run_number),
            HeldAt::TimedOut => format!("Run #{} timed out", run.run_number),
            HeldAt::SignedOut => format!("Run #{} needs sign-in", run.run_number),
            HeldAt::Moved => format!("Run #{}'s checkout moved", run.run_number),
            HeldAt::SettingsChanged => {
                format!("Run #{} changed the agents' settings", run.run_number)
            }
            HeldAt::MergeConflict => format!("Run #{} has a merge conflict", run.run_number),
            HeldAt::Before => format!("Run #{} is {}", run.run_number, state.to_lowercase()),
        };
        let why = run.summary.clone();
        AttentionRequest {
            id: held_run_item_id(&run.id),
            kind: AttentionRequestKind::Setup,
            agent: self
                .record
                .ahead
                .first()
                .map_or_else(default_provider, |step| step.agent.provider.clone()),
            project_name: run.project_name.clone(),
            workflow_name: run.workflow_name.clone(),
            context_label: super::run_context(&run.workflow_name, self.record.work_key.as_ref()),
            run_number: run.run_number,
            machine_name: "This Mac".to_owned(),
            inbox_title: title.clone(),
            inbox_subtitle: why.clone(),
            menubar_title: format!("{} · {title}", run.project_name),
            menubar_subtitle: format!("{} #{}", run.workflow_name, run.run_number),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: state.to_owned(),
            why_text: why.clone(),
            deadline_badge: None,
            timeout_footer: match self.held_at() {
                HeldAt::Checkout if self.settings_wait() => {
                    "Retry checkout or stop the run.".to_owned()
                }
                HeldAt::Checkout => "Retry checkout, restart fresh or stop the run.".to_owned(),
                HeldAt::SettingsChanged => {
                    "Clears once you keep or undo the change, or stop the run.".to_owned()
                }
                HeldAt::MergeConflict => {
                    "Clears once the conflict is resolved and the run goes on, or it's stopped."
                        .to_owned()
                }
                held_at if held_at.retries_step() => {
                    "Clears once the step is retried or the run is stopped.".to_owned()
                }
                _ if self.settings_wait() => {
                    "Clears once the run goes on or is stopped.".to_owned()
                }
                _ => "Clears once the run is resumed, restarted or stopped.".to_owned(),
            },
            note_placeholder: String::new(),
            body: AttentionRequestBody::RunHeld(RunHeldDetail {
                run_id: run.id.clone(),
                state_label: state.to_owned(),
                message: why,
            }),
        }
    }
}

/// Where a run is held: before its step, or at it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeldAt {
    Checkout,
    /// Before its step, which a step it will definitely reach can't run (BRUK-105).
    Before,
    /// At its step, whose agent went quiet for the project's step timeout (BRUK-116).
    TimedOut,
    /// At its step, which found its agent signed out (BRUK-117).
    SignedOut,
    /// At its step, read-only, which moved its checkout in a way Bruk doesn't undo (BRUK-131).
    Moved,
    /// Before its step, an agent step, as an earlier step changed the agents' settings, hooks or
    /// rules (BRUK-154).
    SettingsChanged,
    /// At the end of a parallel block, whose lanes changed files in ways that conflict (BRUK-176).
    MergeConflict,
}

impl HeldAt {
    /// Whether going on runs its step again (Retry Step), rather than going on before it.
    fn retries_step(self) -> bool {
        !matches!(
            self,
            Self::Checkout | Self::Before | Self::SettingsChanged | Self::MergeConflict
        )
    }
}

/// What a run held for `conflict` says: the files and the lanes, and what each way out does.
fn conflict_message(conflict: &factory_workflows::MergeConflict) -> String {
    let cause = conflict.cause();
    let mut chars = cause.chars();
    let cause = chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    });
    format!(
        "{cause}. Keep one lane's version of the files it changed, or resolve the conflicts yourself in {}, then Resume: the run goes on after the block.",
        conflict.dir.display()
    )
}

/// The state a run held for `lock` is in.
fn lock_state(lock: &ChatLock) -> RunExecutionState {
    if lock.is_frozen() {
        RunExecutionState::Frozen
    } else {
        RunExecutionState::NeedsSignIn
    }
}

/// Why a run held before step `before` (or at it, as `held_at` says) can't go on, as step
/// `step` can't run for `lock` (with why its agent needs signing in, when its module says), and
/// what gives it back.
fn held_message(before: &str, step: &str, lock: &ChatLock, held_at: HeldAt) -> String {
    let cause = lock.explained_cause();
    if held_at.retries_step() {
        let fix = match lock {
            ChatLock::Frozen(FrozenChat::UnavailableAccount { .. }) => {
                "Restore access or change accounts before retrying."
            }
            ChatLock::Frozen(FrozenChat::NotAdded(_)) => "Add it to retry the step.",
            ChatLock::Frozen(FrozenChat::ModuleOff { .. }) => {
                "Turn the module on to retry the step."
            }
            ChatLock::Frozen(FrozenChat::NoModule(_)) => {
                "Settings \u{203a} Modules says why a module didn't load."
            }
            ChatLock::Frozen(FrozenChat::ModelGone { .. }) => {
                "Retry the step once it offers the model again."
            }
            ChatLock::Frozen(FrozenChat::ModelUnverified { .. }) => {
                "Check it on its page in Settings \u{203a} Providers to retry the step."
            }
            // Only a chat is saved with an agent id Bruk can't read.
            ChatLock::Frozen(FrozenChat::UnreadableAgent { .. }) => "Stop the run.",
            ChatLock::NeedsSignIn { reason, .. } => match reason {
                SignInNeeded::SignedOut => {
                    "Sign in on its page in Settings \u{203a} Providers to retry the step."
                }
                SignInNeeded::NotInstalled | SignInNeeded::InstallFailed => {
                    "Install it on its page in Settings \u{203a} Providers to retry the step."
                }
                SignInNeeded::Installing => "The step can be retried once it's installed.",
                SignInNeeded::Refused => "Retry Step runs it again once that's fixed.",
            },
        };
        return match (held_at, step == before) {
            (HeldAt::SignedOut, true) => format!("Step '{before}' stopped: {cause}. {fix}"),
            (HeldAt::SignedOut, false) => format!(
                "Step '{before}' stopped as its agent wasn't signed in, and step '{step}' after it can't run now: {cause}. {fix}"
            ),
            (HeldAt::Moved, true) => format!(
                "Step '{before}' moved its checkout, and it can't run again now: {cause}. {fix}"
            ),
            (HeldAt::Moved, false) => format!(
                "Step '{before}' moved its checkout, and step '{step}' after it can't run now: {cause}. {fix}"
            ),
            (_, true) => {
                format!("Step '{before}' timed out, and it can't run again now: {cause}. {fix}")
            }
            (_, false) => format!(
                "Step '{before}' timed out, and step '{step}' after it can't run now: {cause}. {fix}"
            ),
        };
    }
    // A fresh run could load a change to the agents' settings that still waits (BRUK-924).
    let or_restart = |alone, or_fresh| {
        if held_at == HeldAt::SettingsChanged {
            alone
        } else {
            or_fresh
        }
    };
    let fix = match lock {
        ChatLock::Frozen(FrozenChat::UnavailableAccount { .. }) => {
            "Restore access or change accounts before resuming."
        }
        ChatLock::Frozen(FrozenChat::NotAdded(_)) => {
            or_restart("Add it to resume.", "Add it to resume, or restart fresh.")
        }
        ChatLock::Frozen(FrozenChat::ModuleOff { .. }) => or_restart(
            "Turn the module on to resume.",
            "Turn the module on to resume, or restart fresh.",
        ),
        ChatLock::Frozen(FrozenChat::NoModule(_)) => or_restart(
            "Settings \u{203a} Modules says why a module didn't load.",
            "Settings \u{203a} Modules says why a module didn't load. Or restart fresh.",
        ),
        ChatLock::Frozen(FrozenChat::ModelGone { .. }) => or_restart(
            "Resume once it offers the model again.",
            "Resume once it offers the model again, or restart fresh with a model it offers.",
        ),
        ChatLock::Frozen(FrozenChat::ModelUnverified { .. }) => {
            "Check it on its page in Settings \u{203a} Providers to resume."
        }
        // Only a chat is saved with an agent id Bruk can't read.
        ChatLock::Frozen(FrozenChat::UnreadableAgent { .. }) => {
            or_restart("Stop the run.", "Restart fresh.")
        }
        ChatLock::NeedsSignIn { reason, .. } => match reason {
            SignInNeeded::SignedOut => {
                "Sign in on its page in Settings \u{203a} Providers to resume."
            }
            SignInNeeded::NotInstalled | SignInNeeded::InstallFailed => {
                "Install it on its page in Settings \u{203a} Providers to resume."
            }
            SignInNeeded::Installing => "This run can resume once it's installed.",
            SignInNeeded::Refused => or_restart(
                "Resume once that's fixed.",
                "Resume once that's fixed, or restart fresh.",
            ),
        },
    };
    if step == before {
        format!("Stopped before step '{before}': {cause}. {fix}")
    } else {
        format!("Stopped before step '{before}', since step '{step}' can't run: {cause}. {fix}")
    }
}

/// What the run view says of a held run and offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRunBanner {
    pub run_id: String,
    /// Frozen, needing sign-in, or timed out.
    pub state: RunExecutionState,
    /// Why it can't go on, naming the step it stopped before and what can't be reached, and what
    /// gives it back; or that it can. For a run that timed out, how long its step was quiet.
    pub message: String,
    /// What gives it back, besides Resume and Restart Fresh: adding the agent, Settings ›
    /// Modules, or the agent's page.
    pub action: Option<ChatLockAction>,
    /// Everything it needs is reachable again, so Resume goes on from where it stopped.
    pub can_resume: bool,
    /// Restart Fresh is offered: not while an agent it needs is signed out, nor for a run held at
    /// its step, nor while a change to the agents' settings waits for Keep or Undo.
    pub offers_restart_fresh: bool,
    /// The run is held at its step, which timed out (BRUK-116) or found its agent signed out
    /// (BRUK-117), so Resume runs that step again: Retry Step.
    pub retries_step: bool,
    /// Retry Checkout starts this run again from a fresh fetch.
    pub retries_checkout: bool,
    /// File previews while the run waits for a settings decision (BRUK-154).
    pub settings_diffs: Vec<DiffFileChange>,
    /// Keep and Undo are offered in place of Resume: the step the run is held before would load a
    /// change to the agents' settings, and nothing else holds it.
    pub offers_keep_or_undo: bool,
    /// For a run held for a merge conflict (BRUK-176): the lanes whose versions of the files that
    /// conflict it offers to keep (Keep <lane>'s version), by id, in lane order.
    pub keep_lane_versions: Vec<String>,
}

/// The runs held before a step, by run id, and the runs that failed at a step Retry Step can run
/// again (BRUK-250), which aren't held: their records go on the same way.
#[derive(Clone, Default)]
pub(crate) struct HeldRuns {
    /// Runs without a live worker or a committed terminal outcome.
    pub(crate) interrupted: BTreeMap<String, super::recovery::Interrupted>,
    pub(crate) recovery_read_failed: bool,
    pub(crate) runs: BTreeMap<String, HeldRun>,
    /// The runs that failed at a shell command or Comment on issue step, by run
    /// id, with where that step started.
    pub(crate) failed: BTreeMap<String, HeldRun>,
}

/// The signal that holds [`HeldRuns`].
pub(crate) fn held_runs() -> Signal<HeldRuns> {
    global::<HeldRuns>()
}

impl HeldRuns {
    /// The runs the database at `db` has held before a step, and those that failed at a step
    /// Retry Step can run again.
    pub(crate) fn load(db: Option<&Arc<Mutex<ProjectDatabase>>>) -> Self {
        let db = db.and_then(|db| db.lock().inspect_err(|err| {
            log::error!(target: "bruk::storage", "db.list_held_workflow_runs_failed retryable=unavailable err={err}");
        }).ok());
        let by_id = |runs: Vec<(PersistedWorkflowRun, HeldRunRecord)>| {
            runs.into_iter()
                .map(|(mut saved, record)| {
                    saved.view.work_key = saved.work_key.clone();
                    let run = HeldRun {
                        saved,
                        record,
                        checkpoint_waits: false,
                    };
                    (run.saved.id.clone(), run)
                })
                .collect()
        };
        let mut held = Self {
            runs: by_id(
                db.as_ref()
                    .and_then(|db| db.list_held_workflow_runs().inspect_err(|err| {
                        log::error!(target: "bruk::storage", "db.list_held_workflow_runs_failed err={}", err.diagnostic());
                    }).ok())
                    .unwrap_or_default(),
            ),
            failed: by_id(
                db.as_ref()
                    .and_then(|db| db.list_retryable_workflow_runs().inspect_err(|err| {
                        log::error!(target: "bruk::storage", "db.list_retryable_workflow_runs_failed err={}", err.diagnostic());
                    }).ok())
                    .unwrap_or_default(),
            ),
            ..Self::default()
        };
        log::info!(target: "bruk::workflow", "workflow.held_runs.loaded held={} retryable={}", held.runs.len(), held.failed.len());
        if let Some(db) = db.as_ref() {
            super::recovery::discover(db, &mut held);
            // Discovery checks each hold against its checkpoint. If discovery
            // failed, a run can still be here with only its saved hold.
            if held.recovery_read_failed {
                for run in held.runs.values_mut() {
                    run.check_checkpoint(db);
                }
            }
        } else {
            held.recovery_read_failed = true;
        }
        held
    }

    /// The issues of `project_name`'s work queue held runs are for: their items stay in progress.
    pub(crate) fn queue_issues(
        &self,
        project_name: &str,
        queue: &factory_github::ProjectWorkQueue,
    ) -> BTreeSet<WorkKey> {
        self.runs
            .values()
            .filter(|run| run.saved.project_name == project_name)
            .filter_map(|run| run.queue_key(queue))
            .collect()
    }

    /// The held run that is run `run_number` of `workflow_name` in `project_name`.
    pub(crate) fn find(
        &self,
        project_name: &str,
        workflow_name: &str,
        run_number: u32,
    ) -> Option<&HeldRun> {
        find_run(&self.runs, project_name, workflow_name, run_number)
    }

    /// The run that failed at a step Retry Step can run again that is run `run_number` of
    /// `workflow_name` in `project_name` (BRUK-250).
    pub(crate) fn find_failed(
        &self,
        project_name: &str,
        workflow_name: &str,
        run_number: u32,
    ) -> Option<&HeldRun> {
        find_run(&self.failed, project_name, workflow_name, run_number)
    }
}

/// The run of `runs` that is run `run_number` of `workflow_name` in `project_name`.
fn find_run<'r>(
    runs: &'r BTreeMap<String, HeldRun>,
    project_name: &str,
    workflow_name: &str,
    run_number: u32,
) -> Option<&'r HeldRun> {
    runs.values().find(|run| {
        run.saved.project_name == project_name
            && run.saved.workflow_name == workflow_name
            && run.saved.run_number == run_number
    })
}

impl Core {
    fn bound_lock(
        &self,
        id: &str,
        automatic: bool,
        settings: Option<&factory_config::ProjectSettings>,
        agent: &StepAgent,
        with_findings: bool,
    ) -> Option<ChatLock> {
        let provider = &agent.provider;

        if let Some(reason) = policy_problem(&self.preferences, settings, provider, id, automatic) {
            return Some(ChatLock::Frozen(FrozenChat::UnavailableAccount {
                provider: provider.clone(),
                reason,
            }));
        }
        self.account_lock(provider, id, agent.model.as_deref(), with_findings)
    }

    pub(crate) fn bound_holds(
        &self,
        accounts: &RunAccounts,
        settings: Option<&factory_config::ProjectSettings>,
    ) -> BTreeMap<StepAgent, AgentHold> {
        accounts
            .agents
            .iter()
            .filter_map(|agent| {
                let id = accounts
                    .selected(&agent.provider)
                    .map_or("", |a| a.id.as_str());
                let lock = self.bound_lock(id, accounts.automatic, settings, agent, false)?;
                let cause = match accounts.selected(&agent.provider) {
                    Some(account) if account.name != agent.provider.label() => format!(
                        "{} · {} — {}",
                        agent.provider.label(),
                        account.name,
                        lock.cause()
                    ),
                    _ => lock.cause(),
                };
                Some((
                    agent.clone(),
                    AgentHold {
                        needs_sign_in: !lock.is_frozen(),
                        cause,
                    },
                ))
            })
            .collect()
    }

    /// Which of `agents` can't run a step now, and why, as a run looks before each step. An
    /// agent a session or turn found signed out holds no run until its check confirms it
    /// (BRUK-125).
    pub(crate) fn agent_holds(&self, agents: &[StepAgent]) -> BTreeMap<StepAgent, AgentHold> {
        agents
            .iter()
            .filter_map(|agent| {
                let lock = self.step_lock(&agent.provider, agent.model.as_deref())?;
                Some((
                    agent.clone(),
                    AgentHold {
                        needs_sign_in: !lock.is_frozen(),
                        cause: lock.cause(),
                    },
                ))
            })
            .collect()
    }
}

/// Update the displayed copy only. Preserve the request identity, age,
/// selection and notification history across changes in agent access.
pub(crate) fn show_current_hold(item: &mut AttentionRequest) {
    let AttentionRequestBody::RunHeld(detail) = &mut item.body else {
        return;
    };
    held_runs().with(|held| {
        let Some(run) = held.runs.get(&detail.run_id) else {
            return;
        };
        core().with(|core| {
            let Some(summary) = run.live_summary(core) else {
                return;
            };
            let state = run.live_state(core);
            let number = run.saved.run_number;
            let label = state.label();
            item.inbox_title = match state {
                RunExecutionState::SettingsChanged => {
                    format!("Run #{number} changed the agents' settings")
                }
                RunExecutionState::NeedsSignIn => format!("Run #{number} needs sign-in"),
                _ => format!("Run #{number} is {}", label.to_lowercase()),
            };
            item.menubar_title = format!("{} · {}", item.project_name, item.inbox_title);
            item.status_pill = label.to_owned();
            detail.state_label = label.to_owned();
            item.inbox_subtitle.clone_from(&summary);
            item.why_text.clone_from(&summary);
            detail.message = summary;
        });
    });
}

/// The id of run `run_id`'s Inbox item while it is held.
fn held_run_item_id(run_id: &str) -> String {
    format!("run-held:{run_id}")
}

impl Inbox {
    /// Brings held run `run`'s Inbox item, if it has one, up to date with what it offers.
    fn refresh_held_run(&mut self, run: &HeldRun) {
        let now = run.attention_request();
        if let Some(item) = self.inbox.pending.iter_mut().find(|r| r.id == now.id) {
            *item = now;
        }
    }

    /// Files `run`'s Inbox item, unless it has one, and returns the notification to post for it.
    pub(crate) fn file_held_run(
        &mut self,
        run: &HeldRun,
    ) -> Option<nsh_core::notifications::Notification> {
        self.file_saved_request(run.attention_request())
    }

    /// Files interrupted run `item`'s Inbox item, in place of the one it had while it was held.
    pub(crate) fn file_interrupted_run(
        &mut self,
        item: &super::recovery::Interrupted,
    ) -> Option<nsh_core::notifications::Notification> {
        let run = &item.saved;
        let why = item.error.as_ref().unwrap_or(&run.summary).clone();
        let title = format!("Run #{} was interrupted", run.run_number);
        let state = run.status.label().to_owned();
        let id = held_run_item_id(&run.id);
        self.inbox.pending.retain(|pending| pending.id != id);
        self.file_saved_request(AttentionRequest {
            id,
            kind: AttentionRequestKind::Setup,
            agent: default_provider(),
            project_name: run.project_name.clone(),
            workflow_name: run.workflow_name.clone(),
            context_label: super::run_context(&run.workflow_name, run.work_key.as_ref()),
            run_number: run.run_number,
            machine_name: "This Mac".to_owned(),
            inbox_title: title.clone(),
            inbox_subtitle: why.clone(),
            menubar_title: format!("{} · {title}", run.project_name),
            menubar_subtitle: format!("{} #{}", run.workflow_name, run.run_number),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: state.clone(),
            why_text: why.clone(),
            deadline_badge: None,
            timeout_footer: "Open the run to check its last saved work, or stop it.".into(),
            note_placeholder: String::new(),
            body: AttentionRequestBody::RunHeld(RunHeldDetail {
                run_id: run.id.clone(),
                state_label: state,
                message: why,
            }),
        })
    }

    pub(crate) fn file_saved_request(
        &mut self,
        req: AttentionRequest,
    ) -> Option<nsh_core::notifications::Notification> {
        if self.inbox.pending.iter().any(|r| r.id == req.id) {
            return None;
        }
        let notification = nsh_core::notifications::Notification::new(
            req.id.clone(),
            req.menubar_title.clone(),
            req.why_text.clone(),
        );
        self.inbox.pending.insert(0, req);
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
        (self.inbox.notifications_snoozed_minutes.is_none()).then_some(notification)
    }

    /// Closes a gate as soon as its lane stops, including a gate parked by an earlier hold.
    pub(crate) fn settle_stopped_gate(&mut self, gate_id: &str) -> Option<String> {
        self.review_notes.remove(gate_id);
        let answered = self.inbox.settle(gate_id, "Lane stopped", None)?;
        self.sync_inbox_selection_and_drafts();
        Some(answered.id)
    }

    /// Settles run `run_id`'s Inbox item, saying how its hold ended, and returns its id.
    pub(crate) fn settle_held_run(&mut self, run_id: &str, outcome: &str) -> Option<String> {
        let answered = self
            .inbox
            .settle(&held_run_item_id(run_id), outcome, None)?;
        self.sync_inbox_selection_and_drafts();
        Some(answered.id)
    }
}

impl RunViews {
    /// Puts `view` in the run view of its workflow, when that shows run `run_number`.
    pub(crate) fn replace_shown_run(
        &mut self,
        key: &(String, String),
        run_number: u32,
        view: &factory_workflows::WorkflowRunViewData,
    ) {
        if let Some(shown) = self.workflow_runs_detail.get_mut(key)
            && shown.run_number == run_number
        {
            *shown = view.clone();
        }
    }

    /// The held run the run view shows, if it shows one.
    pub(crate) fn shown_held_run<'h>(&self, held: &'h HeldRuns) -> Option<&'h HeldRun> {
        let (project, workflow) = &self.active_workflow_run_key;
        let view = self
            .workflow_runs_detail
            .get(&self.active_workflow_run_key)?;
        if !view.execution_state.is_held() {
            return None;
        }
        held.find(project, workflow, view.run_number)
    }

    /// The state of a held run the run view shows, as what holds it now says.
    pub(crate) fn live_held_state(
        &self,
        core: &Core,
        held: &HeldRuns,
    ) -> Option<RunExecutionState> {
        self.shown_held_run(held).map(|run| run.live_state(core))
    }
}

impl Workflows {
    /// Shows run `run_id`, number `run_number` of workflow `workflow_id` in `project_name`, as
    /// `status` among the workflow's recent runs, adding it if it isn't there.
    pub(crate) fn note_recent_run(
        &mut self,
        project_name: &str,
        workflow_id: &str,
        run_id: &str,
        run_number: u32,
        status: RecentRunStatus,
        summary: &str,
    ) {
        let Some(entry) = self
            .workflows_overviews
            .get_mut(project_name)
            .and_then(|overview| overview.workflow_mut(workflow_id))
        else {
            return;
        };
        if let Some(recent) = entry
            .recent_runs
            .iter_mut()
            .find(|recent| recent.run_number == run_number)
        {
            recent.run_id = run_id.to_owned();
            recent.status = status;
            recent.summary = summary.to_owned();
            return;
        }
        entry.recent_runs.insert(
            0,
            WorkflowRecentRun {
                run_id: run_id.to_owned(),
                run_number,
                summary: summary.to_owned(),
                status,
            },
        );
        entry.recent_runs.truncate(5);
    }
}

/// Holds run `run` as the runner left it: keeps it, files its Inbox item, marks its work queue
/// item, and shows it among its workflow's recent runs. Its record is saved already.
pub(crate) fn hold_run(s: &mut AppStateMut<'_>, run: HeldRun) {
    let saved = &run.saved;
    if let Some(queue) = s.queues.work_queues.get_mut(&saved.project_name)
        && let Some(key) = run.queue_key(queue)
        && queue.mark_item_run_held(&key, saved.run_number, saved.status.label())
    {
        s.queues
            .persist_work_queue_by_name(s.core, &saved.project_name);
    }
    s.workflows.note_recent_run(
        &saved.project_name,
        &saved.workflow_id,
        &saved.id,
        saved.run_number,
        RecentRunStatus::of(saved.status),
        &saved.summary,
    );
    let notification = s.inbox.file_held_run(&run);
    post_mcp_notifications(notification.into_iter().collect());
    log::info!(
        target: "bruk::workflow",
        "workflow.run.held run_id={} run_number={} state={:?} step_index={} started={}",
        saved.id,
        saved.run_number,
        saved.status,
        run.record.before_step.index,
        run.record.resume.is_some()
    );
    s.held.runs.insert(saved.id.clone(), run);
}

impl HeldRun {
    pub(crate) fn gate_id(&self, row: usize) -> String {
        self.saved
            .view
            .steps
            .get(row)
            .and_then(|step| step.gate_id.clone())
            .unwrap_or_else(|| factory_runner_api::approval_gate_id(&self.saved.id, row))
    }
}

/// Match an occurrence ID or an approval from a numbered step.
pub(crate) fn is_gate_of(gate_id: &str, run_id: &str) -> bool {
    if let Some(attempt) = gate_id
        .strip_prefix(run_id)
        .and_then(|id| id.strip_prefix(":gate:"))
    {
        return !attempt.is_empty() && attempt.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    }
    gate_id
        .strip_prefix("gate-")
        .and_then(|rest| rest.strip_prefix(run_id))
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit()))
}

/// Keeps `decision`, given at the approval gate `gate_id` of a run held while that gate waited
/// (BRUK-175), for the gate to take as it opens again when the run goes on; Stop, and what only a
/// live run takes, aren't kept. Returns whether it was.
pub(crate) fn keep_held_gate_answer(
    gate_id: &str,
    decision: &GateDecision,
) -> Result<(), factory_runner_api::ReviewFailure> {
    use factory_runner_api::ReviewFailure as Failure;
    let Some(answer) = decision.answer() else {
        return Err(Failure::Invalid);
    };
    let candidate = held_runs().with_untracked(|held| {
        let run = held
            .runs
            .values()
            .find(|run| is_gate_of(gate_id, &run.saved.id))?;
        let mut record = run.record.clone();
        let resume = record.resume.as_mut()?;
        if resume
            .gate_answers
            .insert(gate_id.to_owned(), answer)
            .is_some()
        {
            return None;
        }
        Some((run.saved.project_id, run.saved.id.clone(), record))
    });
    let Some((project, run_id, record)) = candidate else {
        return Err(Failure::Closed);
    };
    let db = core().with_untracked(|core| core.db.clone());
    if let Some(db) = db {
        let db = db.lock().map_err(|_| Failure::Storage)?;
        if let Err(error) = db.save_held_gate_answer(project, &run_id, gate_id, &record) {
            log::error!(target:"bruk::storage","db.save_held_gate_answer_failed run_id={run_id}");
            return Err(match error {
                factory_storage::StorageError::ReviewFiles => Failure::Files,
                factory_storage::StorageError::Journal(_) => Failure::Closed,
                _ => Failure::Storage,
            });
        }
    } else if gate_id.contains(":gate:") {
        return Err(Failure::Storage);
    }
    // A view subscriber can read both stores. Publish only after the
    // held record and its displayed copy agree about the saved answer.
    batch(|| {
        let mut update = None;
        held_runs().update(|held| {
            if let Some(run) = held.runs.get_mut(&run_id) {
                if let Some(resume) = &record.resume {
                    run.saved
                        .view
                        .facts
                        .queued_reviews
                        .clone_from(&resume.gate_answers);
                    let key = (
                        run.saved.project_name.clone(),
                        run.saved.workflow_name.clone(),
                    );
                    update = Some((key, resume.gate_answers.clone()));
                }
                run.record = record;
            }
        });
        if let Some((key, answers)) = update {
            run_views().update(|v| {
                if v.workflow_run_slots.get(&key) == Some(&run_id)
                    && let Some(view) = v.workflow_runs_detail.get_mut(&key)
                {
                    view.facts.queued_reviews = answers;
                }
            });
        }
    });
    crate::dashboard::refresh_dashboard();
    log::info!(
        target: "bruk::workflow",
        "workflow.run.held_gate_answer_kept run_id={run_id} gate_id={gate_id}"
    );
    Ok(())
}

/// Files the Inbox items of the runs held when Bruk opened.
pub(crate) fn file_held_run_items(
    inbox: &mut Inbox,
    held: &HeldRuns,
    db: Option<&ProjectDatabase>,
) {
    for item in held.interrupted.values() {
        if let Some(journal) = &item.journal {
            inbox.restore_questions(&item.saved, journal);
        }
        let _ = inbox.file_interrupted_run(item);
    }
    for run in held.runs.values() {
        let journal = db.and_then(|db| {
            db.workflow_journal(run.saved.project_id, &run.saved.id)
                .ok()
                .flatten()
        });
        if !journal.as_ref().is_some_and(|j| j.waiting_for_answers()) {
            let _ = inbox.file_held_run(run);
        }
        let (Some(db), Some(journal)) = (db, journal) else {
            continue;
        };
        let saved = &run.saved;
        inbox.restore_questions(saved, &journal);

        // A held review need not declare local files. Match both the
        // pending work in the checkpoint and the exact row presented.
        let mut pending = journal
            .checkpoint()
            .unanswered_gates()
            .collect::<BTreeSet<_>>();
        if pending.is_empty() {
            continue;
        }
        for json in db
            .review_requests(saved.project_id, &saved.id)
            .unwrap_or_default()
        {
            if let Ok(event) = RunnerEvent::from_history_json(&json)
                && let Some(gate) = super::registry::ReviewGate::from_event(&event)
                && saved.view.steps.get(gate.step_index).is_some_and(|step| {
                    step.status == factory_workflows::RunStepStatus::NeedsApproval
                        && step.gate_id.as_ref() == Some(&gate.gate_id)
                })
                && pending.remove(&gate.gate_id)
            {
                let gate = gate.with_original_files(Some(&saved.view));
                let _ = inbox.file_saved_request(gate.attention_request(
                    &saved.project_name,
                    &saved.workflow_name,
                    saved.run_number,
                    saved.work_key.as_ref(),
                ));
                if pending.is_empty() {
                    break;
                }
            }
        }
    }
}

/// The held run the run view shows: what it says of it and offers. `None` when it shows no held
/// run.
pub fn active_held_run_banner() -> Option<HeldRunBanner> {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| views.shown_held_run(held).map(|run| run.banner(core)))
        })
    })
}

/// How many runs of `workflow_name` in project `project_id` are held, and as what: needing
/// sign-in when any of them does, else frozen. `None` when none is.
pub fn held_runs_for_workflow(
    project_id: ProjectId,
    workflow_name: &str,
) -> Option<(RunExecutionState, usize)> {
    held_run_count(project_id, Some(workflow_name))
}

/// How many runs of project `project_id` are held, and as what, as [`held_runs_for_workflow`]
/// counts them, for the sidebar's Workflows entry.
pub fn held_runs_for_project(project_id: ProjectId) -> Option<(RunExecutionState, usize)> {
    held_run_count(project_id, None)
}

fn held_run_count(
    project_id: ProjectId,
    workflow_name: Option<&str>,
) -> Option<(RunExecutionState, usize)> {
    core().with(|core| {
        let project = core.factory.project(project_id)?.name.clone();
        held_runs().with(|held| {
            let states: Vec<RunExecutionState> = held
                .runs
                .values()
                .filter(|run| {
                    run.saved.project_name == project
                        && workflow_name.is_none_or(|name| run.saved.workflow_name == name)
                })
                .map(|run| run.live_state(core))
                .collect();
            let state = if states.contains(&RunExecutionState::NeedsSignIn) {
                RunExecutionState::NeedsSignIn
            } else {
                *states.first()?
            };
            Some((state, states.len()))
        })
    })
}

/// Checks again the agents of held run `run_id` when what holds it comes from their last check,
/// which may be out of date. Called as the run opens.
pub(crate) fn recheck_held_run_agents(run_id: &str) {
    let provider = core().with_untracked(|core| {
        held_runs().with_untracked(|held| held.runs.get(run_id)?.agent_to_check_again(core))
    });
    if let Some(provider) = provider {
        refresh_account_status(&provider);
    }
}

/// Checks again the agents of the held run the run view shows, if it shows one.
pub(crate) fn recheck_shown_held_run_agents() {
    let run_id = run_views().with_untracked(|views| {
        held_runs()
            .with_untracked(|held| views.shown_held_run(held).map(|run| run.saved.id.clone()))
    });
    if let Some(run_id) = run_id {
        recheck_held_run_agents(&run_id);
    }
}

/// Opens held run `run_id` in the run view, in place of the run its workflow's run view shows.
pub fn open_held_run(run_id: &str) {
    if held_runs().with_untracked(|held| held.interrupted.contains_key(run_id)) {
        super::view::open_workflow_run_by_id(run_id);
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.runs.get(run_id).cloned()) else {
        return;
    };
    if crate::projects::redirect_archived_project(&run.saved.project_name) {
        return;
    }
    let key = (
        run.saved.project_name.clone(),
        run.saved.workflow_name.clone(),
    );
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                run_views().update(|views| {
                    // A run of the workflow still going keeps its view, in the background.
                    let mut view = run.saved.view.clone();
                    if let Some(resume) = &run.record.resume {
                        view.facts.queued_reviews.clone_from(&resume.gate_answers);
                    }
                    views.show_run(&key, &run.saved.id, view);
                    views.active_workflow_run_key = key.clone();
                    core.selected_project = Some(run.saved.project_id);
                    shell.expanded_projects.insert(run.saved.project_id);
                    shell.active_view = ActiveView::WorkflowRun;
                    shell.status_message = None;
                })
            })
        })
    });
    recheck_held_run_agents(run_id);
}

/// Goes on with held run `run_id` from the step it stopped before (or starts it, if it stopped
/// before it started), once everything it needs is reachable again.
pub fn resume_held_run(run_id: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.runs.get(run_id).cloned()) else {
        log::warn!(target: "bruk::workflow",
            "workflow.run.resume_refused run_id={run_id} reason=not_held");
        return;
    };
    let held_at = run.held_at();
    // A run whose next step would load a change to the agents' settings goes on through Keep or
    // Undo (BRUK-154).
    if run.needs_settings_review() {
        log::warn!(target: "bruk::workflow",
            "workflow.run.resume_refused run_id={run_id} reason=settings_decision_needed");
        return;
    }
    run.try_kept_sign_outs_again();
    // One held for a merge conflict goes on once people resolved it (BRUK-176): a step after the
    // block that can't run holds it again, before that step.
    let locked = core().with_untracked(|core| run.locked_step(core));
    if held_at != HeldAt::MergeConflict
        && let Some((step, lock)) = locked
    {
        log::warn!(target: "bruk::workflow",
            "workflow.run.resume_refused run_id={run_id} reason=agent_locked state={:?}", lock_state(&lock));
        let message = run.locked_message(&step.title, &lock);
        shell().update(|shell| shell.status_message = Some(message));
        return;
    }
    let run_number = run.saved.run_number;
    // A run held at its step goes on by running it again (Retry Step).
    let (outcome, status) = if held_at == HeldAt::Checkout {
        (
            "Retried checkout",
            format!("Retrying checkout for run #{run_number}"),
        )
    } else if held_at.retries_step() {
        (
            "Retried step",
            format!(
                "Retrying step '{}' of run #{run_number}",
                run.record.before_step.title
            ),
        )
    } else {
        ("Resumed", format!("Resuming run #{run_number}"))
    };
    go_on_with(run, run_id, outcome, status);
}

/// Goes on with held run `run` (`run_id`): its Inbox item settles as `outcome`, and the window
/// says `status`; or says why it couldn't.
fn go_on_with(run: HeldRun, run_id: &str, outcome: &str, status: String) {
    match resume_run(run) {
        Ok(()) => {
            let mut closed = None;
            batch(|| {
                held_runs().update(|held| {
                    held.runs.remove(run_id);
                });
                inbox().update(|inbox| closed = inbox.settle_held_run(run_id, outcome));
                shell().update(|shell| {
                    shell.status_message = Some(status);
                });
            });
            close_notifications(closed.into_iter().collect());
        }
        Err(err) => {
            shell().update(|shell| shell.status_message = Some(err));
        }
    }
}

/// Puts lane `lane`'s version of each file it changed that conflicts in place of what the merge
/// left there, in held run `run_id`, held for a merge conflict at the end of a parallel block, then
/// goes on with the run (BRUK-176): Keep <lane>'s version. Files that lane didn't change that
/// still conflict hold it again.
pub fn keep_held_run_lane_version(run_id: &str, lane: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.runs.get(run_id).cloned()) else {
        return;
    };
    let Some(conflict) = run.record.merge_conflict.as_ref() else {
        return;
    };
    let run_number = run.saved.run_number;
    use super::audit;
    audit::record(
        run_id,
        audit::request("keep_lane", "conflict")
            .field("lane_id", factory_workflow_runtime::audit::sha256(lane)),
    );
    match crate::state::runner().keep_lane_version(conflict, lane) {
        Ok(files) => log::info!(
            target: "bruk::workflow",
            "workflow.run.lane_version_kept run_id={run_id} run_number={run_number} lane={lane} files={}",
            files.len()
        ),
        Err(err) => {
            log::warn!(
                target: "bruk::workflow",
                "workflow.run.lane_version_failed run_id={run_id} lane={lane}"
            );
            shell().update(|shell| {
                shell.status_message = Some(format!(
                    "Run #{run_number} couldn't keep {lane}'s version: {err}"
                ));
            });
            return;
        }
    }
    run.try_kept_sign_outs_again();
    go_on_with(
        run,
        run_id,
        &format!("Kept {lane}'s version"),
        format!("Kept {lane}'s version and resumed run #{run_number}"),
    );
}

/// Held run `run_id`, compared with its checkpoint again: a fresh run could load a change to the
/// agents' settings that waits only there. What the run view and its Inbox item offer follows.
fn recheck_held_run(run_id: &str) -> Option<HeldRun> {
    let mut run = held_runs().with_untracked(|held| held.runs.get(run_id).cloned())?;
    let before = run.checkpoint_waits;
    if let Some(db) = core().with_untracked(|core| core.db.clone()) {
        match db.lock() {
            Ok(db) => run.check_checkpoint(&db),
            Err(_) => run.checkpoint_waits = true,
        }
    }
    if run.checkpoint_waits != before {
        batch(|| {
            held_runs().update(|held| {
                held.runs.insert(run_id.to_owned(), run.clone());
            });
            inbox().update(|inbox| inbox.refresh_held_run(&run));
        });
    }
    Some(run)
}

/// Starts a new run of held run `run_id`'s workflow with the inputs it was started with, for the
/// same issue, and stops the held one, keeping its finished work and its worktree. The new run
/// takes the held one's place in the work queue. A workflow switched off since starts none.
pub fn restart_held_run_fresh(run_id: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = recheck_held_run(run_id) else {
        return;
    };
    if run.settings_wait() {
        log::warn!(target: "bruk::workflow",
            "workflow.run.restart_fresh_refused run_id={run_id} reason=settings_decision_needed");
        set_status_message(
            "Review the pending agent settings before restarting. A fresh run could load them without your approval.",
        );
        return;
    }
    let HeldRun { saved, record, .. } = run;
    // Older records only carry the primary work key.
    let mut keys = record.input_keys.clone();
    keys.extend(record.work_key.clone());
    let accounts = saved.view.accounts.as_ref();
    let prior = accounts.map(RunAccounts::choices).unwrap_or_default();
    let (project, workflow) = (saved.project_name, saved.workflow_id);
    let id = run_id.to_owned();
    crate::manual_start::request_with_accounts(
        project,
        keys,
        workflow,
        prior,
        move |_, choices| restart_confirmed(&id, &record, choices),
    );
}

/// Restarts held run `run_id` once the accounts are confirmed, which can be much later: only as it
/// was held then (`asked`), and with no change to the agents' settings waiting (BRUK-924).
pub(crate) fn restart_confirmed(run_id: &str, asked: &HeldRunRecord, choices: AccountChoices) {
    let Some(run) = recheck_held_run(run_id) else {
        return;
    };
    let waits = run.settings_wait();
    if waits || run.record != *asked {
        let reason = if waits {
            "settings_decision_needed"
        } else {
            "hold_changed"
        };
        log::warn!(target: "bruk::workflow",
            "workflow.run.restart_fresh_refused run_id={run_id} reason={reason}");
        set_status_message("The run changed. Open it and check what it needs.");
        return;
    }
    let saved = &run.saved;
    use super::audit;
    audit::record(run_id, audit::request("restart_fresh", "run"));
    let started = spawn_real_workflow_run(
        &saved.project_name,
        &saved.workflow_id,
        RunInputs::Again(Box::new(held_run_start(&run.record))),
        true,
        choices,
    );
    let (new_run_id, new_number) = match started {
        Ok(started) => started,
        Err(err) => {
            let message = err.message();
            shell().update(|shell| shell.status_message = Some(message));
            return;
        }
    };
    log::info!(
        target: "bruk::workflow",
        "workflow.run.restart_fresh run_id={run_id} run_number={} new_run_id={new_run_id} new_run_number={new_number}",
        saved.run_number
    );
    audit::record(
        run_id,
        factory_workflow_runtime::audit::Observation::new("restart_fresh", "run", "confirmed")
            .field("replacement_run_id", new_run_id.clone()),
    );
    // The new run is the work queue item's run now.
    if let Some(key) = crate::work_queue::queues()
        .with_untracked(|queues| run.queue_key(queues.work_queues.get(&saved.project_name)?))
    {
        let db = core().with_untracked(|core| core.db.clone());
        if let Ok(mut reg) = runner_registry().lock() {
            reg.queue_items.insert(
                new_run_id,
                QueueItem::new(db.as_ref(), &saved.project_name, &key),
            );
        }
        core().with_untracked(|core| {
            crate::work_queue::queues().update(|queues| {
                let queue = queues.ensure_queue_mut(core, &saved.project_name);
                if let Some(item) = queue.work_item_mut(&key) {
                    item.run_number = Some(new_number);
                    item.status_text = format!("Run #{new_number} started");
                }
                queues.persist_work_queue_by_name(core, &saved.project_name);
            });
        });
    }
    let summary = format!(
        "Stopped '{}': restarted fresh as run #{new_number}",
        saved.workflow_name
    );
    end_held_run(&run, summary, "Restarted fresh", false, false);
}

/// Ends held run `run_id`: Stop Run on a run that is held. Returns whether it was held.
pub fn stop_held_run(run_id: &str) -> bool {
    if let Some(run) = held_runs().with_untracked(|held| held.interrupted.get(run_id).cloned()) {
        if let Some(checking) = &run.checking {
            super::audit::record(run_id, super::audit::request("cancel", "recovery"));
            checking.cancel();
            return true;
        }
        if !runner_registry()
            .lock()
            .is_ok_and(|r| !r.active_runs.contains_key(run_id))
        {
            set_status_message("Wait until recovery finishes checking the operation.");
            return false;
        }
        let summary = format!("Stopped interrupted run #{}", run.saved.run_number);
        return end_saved_run(
            SavedRun::Interrupted(&run),
            summary,
            "Stopped run",
            true,
            false,
        );
    }
    let Some(run) = held_runs().with_untracked(|held| held.runs.get(run_id).cloned()) else {
        return false;
    };
    let summary = format!(
        "Stopped '{}' while it was {}",
        run.saved.workflow_name,
        run.saved.status.label().to_lowercase()
    );
    end_held_run(&run, summary, "Stopped run", true, true)
}

/// Saves held run `run` as stopped with `summary` and lets it go: its Inbox item settles as
/// `outcome`, and its view and recent run say so. Its work queue item ends as stopped when
/// `finishes_queue_item`, and its worktree goes, as a stopped run's does, when `may_clean_up`.
/// Its history ends with that end, which it never reported itself (BRUK-165).
fn end_held_run(
    run: &HeldRun,
    summary: String,
    outcome: &str,
    finishes_queue_item: bool,
    may_clean_up: bool,
) -> bool {
    end_saved_run(
        SavedRun::Held(run),
        summary,
        outcome,
        finishes_queue_item,
        may_clean_up,
    )
}

enum SavedRun<'a> {
    Held(&'a HeldRun),
    Interrupted(&'a super::recovery::Interrupted),
}

fn end_saved_run(
    run: SavedRun<'_>,
    summary: String,
    outcome: &str,
    finishes_queue_item: bool,
    may_clean_up: bool,
) -> bool {
    let (mut saved, record) = match run {
        SavedRun::Held(item) => (item.saved.clone(), Some(&item.record)),
        SavedRun::Interrupted(item) => (item.saved.clone(), None),
    };
    let run_id = saved.id.clone();
    super::audit::record(&run_id, super::audit::request("stop", "run"));
    let usage = saved.view.usage.clone();
    let end = RunnerEvent::RunFinished {
        workflow_started: false,
        failed_step_index: None,
        status: RunExecutionState::Stopped,
        total_duration_ms: saved.duration_ms,
        total_tokens: usage.tokens,
        total_cost_micros: usage.spent_micros,
        cost_is_estimate: usage.cost_is_estimate,
        estimated_cost_micros: usage.estimated_micros,
        cost_unreported: usage.cost_unreported,
        summary: summary.clone(),
        error: None,
    };
    let boundary = RunnerEvent::Recorded {
        fact: Box::new(factory_workflows::run_facts::RunFact::SegmentEndV1 {
            failure: None,
            at: factory_workflows::run_facts::Moment {
                unix_ms: factory_types::current_unix_millis(),
                segment: u64::MAX,
                tick_ms: 0,
            },
            status: RunExecutionState::Stopped,
        }),
    };
    apply_runner_event_to_view_data(&mut saved.view, &boundary);
    apply_runner_event_to_view_data(&mut saved.view, &end);
    // Stopped, as that end left its view.
    saved.status = saved.view.execution_state;
    saved.summary = summary.clone();
    saved.finished_at = Some(current_unix_seconds());
    if let Some(db) = core().with_untracked(|c| c.db.clone()) {
        let result = (|| -> Result<(), String> {
            let history = [
                boundary.to_history_json().map_err(|e| e.to_string())?,
                end.to_history_json().map_err(|e| e.to_string())?,
            ];
            if let SavedRun::Interrupted(item) = run {
                if let Some(journal) = &item.journal {
                    let store = factory_storage::JournalStore::new(db, saved.project_id);
                    let mut journal = journal.as_ref().clone();
                    journal.stop_interrupted(&store, &history)?;
                    if let Some(t) = core().with_untracked(|c| c.agent_modules().telemetry()) {
                        factory_runner_api::telemetry::stopped(&t, &journal);
                    }
                } else {
                    db.lock()
                        .map_err(|_| "Run storage is unavailable")?
                        .stop_unreadable_run(
                            &saved,
                            item.revision.ok_or("Reopen Bruk to check the saved run")?,
                            &history[1],
                        )
                        .map_err(|e| e.to_string())?;
                }
                return Ok(());
            }
            let journal = db
                .lock()
                .map_err(|_| "Run storage is unavailable")?
                .workflow_journal(saved.project_id, &run_id)
                .map_err(|e| e.to_string())?;
            if let Some(mut journal) = journal {
                let store = factory_storage::JournalStore::new(db, saved.project_id);
                journal.stop_held(&store, &history)?;
                if let Some(t) = core().with_untracked(|c| c.agent_modules().telemetry()) {
                    factory_runner_api::telemetry::stopped(&t, &journal);
                }
            }
            Ok(())
        })();
        if let Err(err) = result {
            set_status_message(format!("Could not stop the run. {err}"));
            return false;
        }
    } else if matches!(run, SavedRun::Interrupted(_)) {
        set_status_message("Could not stop the interrupted run. Reopen Bruk to check storage.");
        return false;
    }
    let mut finished_key = None;
    let key = (saved.project_name.clone(), saved.workflow_name.clone());
    let mut closed = None;
    let mut closed_gates = Vec::new();
    let mut worktree_goes = false;
    let mut keep_failed = true;
    update_app_state(|s| {
        if let Some(db) = s.core.db.as_ref() {
            history::save(
                db,
                &run_id,
                saved.project_id,
                vec![end],
                &run_name(saved.run_number, &saved.workflow_name),
            );
        }
        if let Some(db) = s.core.db.as_ref()
            && let Ok(db) = db.lock()
            && crate::runs::save_run_record(&db, &saved).is_err()
        {
            log::error!(
                target: "bruk::storage",
                "db.save_workflow_run_failed run_id={run_id}"
            );
        }
        s.held.runs.remove(&run_id);
        s.held.interrupted.remove(&run_id);
        s.workspace.saved_run_changed(s.core, saved.project_id);
        s.runs_overview.saved_run_changed(saved.project_id);
        crate::run_page::history::invalidate();
        s.run_views
            .replace_shown_run(&key, saved.run_number, &saved.view);
        closed = s.inbox.settle_held_run(&run_id, outcome);
        closed_gates.extend(s.inbox.close_questions(&run_id, None));
        // The approval gates it was held waiting at (BRUK-175) wait no more.
        let gates: Vec<String> = s
            .inbox
            .inbox
            .pending
            .iter()
            .filter(|item| is_gate_of(&item.id, &run_id))
            .map(|item| item.id.clone())
            .collect();
        for gate in gates {
            s.inbox.review_notes.remove(&gate);
            if let Some(answered) =
                s.inbox
                    .inbox
                    .settle(&gate, "No longer needed: the run ended", None)
            {
                closed_gates.push(answered.id);
            }
        }
        if !closed_gates.is_empty() {
            s.inbox.sync_inbox_selection_and_drafts();
        }
        if finishes_queue_item
            && let Some(queue) = s.queues.work_queues.get_mut(&saved.project_name)
            && let Some(issue) = saved.work_key.clone()
            && queue.finish_item_run(&issue, saved.run_number, QueueRunOutcome::Stopped)
        {
            finished_key = Some(issue);
            s.queues
                .persist_work_queue_by_name(s.core, &saved.project_name);
        }
        s.workflows.note_recent_run(
            &saved.project_name,
            &saved.workflow_id,
            &run_id,
            saved.run_number,
            RecentRunStatus::of(RunExecutionState::Stopped),
            &summary,
        );
        s.dashboard.refresh_dashboard_dataset(s.core, s.chats);
        s.shell.status_message = Some(summary.clone());
        keep_failed = s.core.preferences.advanced.keep_worktrees_on_failure;
        worktree_goes = may_clean_up
            && run_worktree_goes(
                RunExecutionState::Stopped,
                s.settings
                    .project_settings
                    .get(&saved.project_name)
                    .is_none_or(|ps| ps.auto_cleanup_worktrees),
                s.core.preferences.advanced.keep_worktrees_on_failure,
            );
    });
    close_notifications(closed.into_iter().chain(closed_gates).collect());
    log::info!(
        target: "bruk::workflow",
        "workflow.run.held_ended run_id={run_id} run_number={} worktree_goes={worktree_goes}",
        saved.run_number
    );
    if finishes_queue_item {
        if let Some(issue) = &finished_key {
            spawn_working_label_update(&saved.project_name, issue, false);
        }
        // The stopped run starts the next queued issue that can start (BRUK-141).
        crate::work_queue::start_matching_work(&saved.project_name, finished_key.as_ref());
    }
    // The copies its parallel blocks' writing lanes worked in (BRUK-176) go as a stopped run's
    // do: unless failed runs keep theirs.
    let root = core().with_untracked(|core| super::spawn::run_directory(core, &run_id).ok());
    let Some(root) = root else { return true };
    let mut copies = record.map(held_lane_copies).unwrap_or_default();
    copies.retain(|dir| factory_runner_api::is_run_lane(&root, dir));
    if may_clean_up && !keep_failed && !copies.is_empty() {
        let runner = crate::state::runner();
        let removing = work_in_flight().start(format!(
            "{}: removing its lanes' copies",
            run_name(saved.run_number, &saved.workflow_name)
        ));
        Owner::detached().run(|| {
            spawn(async move {
                let _removing = removing;
                let _ = spawn_blocking_task(move || runner.remove_lane_copies(&copies)).await;
            });
        });
    }
    let checkout = record.and_then(|r| r.resume.as_ref()).filter(|resume| {
        resume.is_isolated_worktree
            && resume.working_dir == root.join(factory_runner_api::RUN_WORKTREE_DIR)
            && !resume.working_dir.is_symlink()
    });
    if worktree_goes && let Some(resume) = checkout {
        let project_root = core().with_untracked(|core| {
            core.factory
                .project(saved.project_id)
                .map(|project| (project.root_path.clone(), project.default_branch.clone()))
        });
        let base_branch = project_settings().with_untracked(|settings| {
            settings
                .project_settings
                .get(&saved.project_name)
                .map(|ps| ps.default_branch.trim().to_owned())
                .filter(|branch| !branch.is_empty())
        });
        let ssh_auth_sock = core().with_untracked(|core| {
            Some(core.preferences.advanced.ssh_auth_sock.trim().to_owned())
                .filter(|sock| !sock.is_empty())
        });
        if let Some((root, default_branch)) = project_root {
            let checkout = RunCheckout {
                project_root: root,
                worktree: resume.working_dir.clone(),
                branch: resume.branch_name.clone(),
                base_branch: base_branch.unwrap_or(default_branch),
            };
            let removing = work_in_flight().start(format!(
                "{}: removing its worktree",
                run_name(saved.run_number, &saved.workflow_name)
            ));
            Owner::detached().run(|| {
                spawn(async move {
                    let _removing = removing;
                    clean_up_finished_run_worktree(&run_id, checkout, ssh_auth_sock).await;
                });
            });
        }
    }
    true
}

/// The copies of its files a held run's parallel blocks' writing lanes worked in that it keeps
/// (BRUK-176): those it kept as it was held, and those of the lanes it goes on in.
fn held_lane_copies(record: &HeldRunRecord) -> Vec<std::path::PathBuf> {
    let Some(resume) = record.resume.as_ref() else {
        return Vec::new();
    };
    resume.lane_copies.clone()
}

/// Keeps every run still going told which agents and models can't run a step now, as Bruk's
/// settings change: agents added and removed, modules turned on and off, agents signing in and
/// out, and the models they list. A run stops before its next step once one it will definitely
/// reach can't (BRUK-105, BRUK-169). Call it once, from inside the window.
pub fn watch_run_access() {
    effect(move || {
        // What a run's agents can reach is read from the preferences (the agents added, their last
        // checks, the models they listed) and the module host's word on their modules.
        core().with(|core| {
            // Only this Bruk's runs: one process can hold more than one Bruk (tests do), and
            // another's runs go by its own settings.
            let runs: Vec<_> = runner_registry()
                .lock()
                .map(|reg| {
                    reg.active_runs
                        .values()
                        .filter(|run| run.record.started_in(core.db.as_ref()))
                        .map(|run| {
                            (
                                run.access.clone(),
                                run.agents.clone(),
                                run.record.project_name.clone(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            project_settings().with(|state| {
                for (access, agents, name) in runs {
                    let holds = match access.accounts() {
                        Some(accounts) => {
                            core.bound_holds(accounts, state.project_settings.get(&name))
                        }
                        None => core.agent_holds(&agents),
                    };
                    access.set(holds);
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use factory_types::AgentProviderId;

    use super::*;

    /// A gate's id names its run and its step (BRUK-175): `gate-<run id>-<step index>`.
    #[test]
    fn a_gate_id_names_its_run() {
        assert!(is_gate_of("gate-run-7-3", "run-7"));
        assert!(is_gate_of("run-7:gate:ad1c-42", "run-7"));
        assert!(!is_gate_of("run-70:gate:ad1c-42", "run-7"));
        assert!(!is_gate_of("run-7:gate:", "run-7"));
        assert!(!is_gate_of("gate-run-7-3", "run-"));
        assert!(!is_gate_of("gate-run-70-3", "run-7"));
        assert!(!is_gate_of("gate-run-7-", "run-7"));
        assert!(!is_gate_of("gate-run-7-x", "run-7"));
        assert!(!is_gate_of("held-run-7", "run-7"));
    }

    #[test]
    fn a_run_held_for_a_sign_in_that_cant_work_says_why() {
        let lock = ChatLock::NeedsSignIn {
            provider: AgentProviderId::from_static("claude"),
            reason: SignInNeeded::SignedOut,
            why: Some(
                "Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page.".to_owned(),
            ),
        };
        assert_eq!(
            held_message("Review", "Review", &lock, HeldAt::Before),
            "Stopped before step 'Review': Claude isn't signed in. Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page. Sign in on its page in Settings \u{203a} Providers to resume."
        );
        assert_eq!(
            held_message("Review", "Review", &lock, HeldAt::SignedOut),
            "Step 'Review' stopped: Claude isn't signed in. Claude signs in with Amazon Bedrock, but its AWS region isn't set: set it under Amazon Bedrock on Claude's settings page. Sign in on its page in Settings \u{203a} Providers to retry the step."
        );
        // Without a reason from the module, it says only that.
        let bare = ChatLock::NeedsSignIn {
            provider: AgentProviderId::from_static("claude"),
            reason: SignInNeeded::SignedOut,
            why: None,
        };
        assert_eq!(
            held_message("Review", "Review", &bare, HeldAt::Before),
            "Stopped before step 'Review': Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to resume."
        );
    }

    /// A sign-out its step found that the agent's check can't verify (BRUK-157) says the sign-in
    /// was refused and what to do, and that Retry Step runs the step again.
    #[test]
    fn a_run_held_for_a_refused_sign_in_says_what_to_do_and_to_retry() {
        let why = "Claude reaches Google Vertex AI with your Google Cloud credentials, which it can't check before it uses them: when Google refuses them, refresh them (gcloud auth application-default login), or check that the model is enabled for Vertex AI in the region";
        let lock = ChatLock::NeedsSignIn {
            provider: AgentProviderId::from_static("claude"),
            reason: SignInNeeded::Refused,
            why: Some(why.to_owned()),
        };
        assert_eq!(
            held_message("Review", "Review", &lock, HeldAt::SignedOut),
            format!(
                "Step 'Review' stopped: Claude's sign-in was refused. {why}. Retry Step runs it again once that's fixed."
            )
        );
        assert_eq!(
            held_message("Plan", "Review", &lock, HeldAt::Before),
            format!(
                "Stopped before step 'Plan', since step 'Review' can't run: Claude's sign-in was refused. {why}. Resume once that's fixed, or restart fresh."
            )
        );
    }
}

#[cfg(test)]
mod settings_tests;
