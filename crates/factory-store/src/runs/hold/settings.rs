//! Determine which pending change to the agents' settings the next step
//! would load. Keep and Undo settle that change only, and a run cannot
//! restart fresh while any change is pending (BRUK-924).

use super::*;
use crate::runs::spawn::{PreparedResume, prepare_resume};
use factory_runner_api::LANE_COPY_PREFIX;
use factory_workflows::{HeldStep, RunResume, StepSettingsChange};
use std::path::Path;

impl HeldRun {
    /// Every change to the agents' settings nobody has kept or put back yet, in the run's working
    /// directory and its lanes' copies, in the order they were made.
    pub(super) fn waiting_settings(&self) -> impl Iterator<Item = &StepSettingsChange> {
        self.record
            .resume
            .iter()
            .flat_map(RunResume::waiting_settings)
    }

    /// Whether any change to the agents' settings waits for Keep or Undo, whatever holds the run:
    /// a fresh run isn't offered then, as one in the same checkout could load it (BRUK-924).
    pub(in crate::runs) fn settings_wait(&self) -> bool {
        self.record.settings_changed
            || self.checkpoint_waits
            || self.waiting_settings().next().is_some()
    }

    /// Notes whether a change waits by its checkpoint in `db` alone ([`Self::checkpoint_waits`]).
    pub(super) fn check_checkpoint(&mut self, db: &ProjectDatabase) {
        let waiting = match db.workflow_journal(self.saved.project_id, &self.saved.id) {
            Ok(Some(journal)) => !journal.checkpoint().host().pending_settings.is_empty(),
            // An older Bruk held it without one.
            Ok(None) => false,
            Err(_) => true,
        };
        self.checkpoint_waits = waiting && self.waiting_settings().next().is_none();
    }

    /// Where the change Keep and Undo act on is in [`Self::waiting_settings`]: the first in a folder
    /// the runner found the step it is held before would load the agents' settings from. `None` when
    /// Resume (or Retry Step) goes on instead. The runner checks again before that step, so Resume
    /// never gets past a change that had to be settled.
    fn settings_to_review(&self) -> Option<usize> {
        let held_at = self.held_at();
        if !matches!(held_at, HeldAt::SettingsChanged | HeldAt::Before)
            || self.saved.status == RunExecutionState::Paused
        {
            return None;
        }
        let resume = self.record.resume.as_ref()?;
        match &resume.settings_dirs {
            Some(dirs) => self.waiting_settings().position(|change| {
                dirs.iter()
                    .any(|dir| dir == change.dir_or(&resume.working_dir))
            }),
            None => self.older_settings_to_review(resume, held_at),
        }
    }

    /// [`Self::settings_to_review`] for a record an older Bruk saved, which doesn't say what the
    /// step would load. Only a change that is surely the step's counts: with any doubt it offers
    /// Resume, and the runner holds the run again, for the right change, if one has to be settled.
    fn older_settings_to_review(&self, resume: &RunResume, held_at: HeldAt) -> Option<usize> {
        let held_for_change = held_at == HeldAt::SettingsChanged;
        let step = &self.record.before_step;
        let loads_settings = held_for_change
            || step.path.id().is_none_or(|id| {
                // Steps of a composite can have the id of one outside it.
                let ahead = &self.record.ahead;
                ahead
                    .iter()
                    .any(|agent| agent.step_id == id && agent.title == step.title)
            });
        if !loads_settings {
            return None;
        }
        self.waiting_settings()
            .position(|change| match &change.dir {
                None => true,
                Some(dir) => {
                    *dir == resume.working_dir
                        || change
                            .lane
                            .as_deref()
                            .is_some_and(|lane| is_only_copy_of(resume, step, lane, dir))
                }
            })
            // The runner held it for a change, so a single one is the one.
            .or_else(|| (held_for_change && self.waiting_settings().count() == 1).then_some(0))
    }

    /// Whether it goes on through Keep or Undo in place of Resume, once its agents are reachable.
    pub(super) fn needs_settings_review(&self) -> bool {
        self.settings_to_review().is_some()
    }

    /// The change Keep and Undo act on, when they're what goes on with the run.
    pub(super) fn reviewed_settings(&self) -> Option<&StepSettingsChange> {
        self.waiting_settings().nth(self.settings_to_review()?)
    }

    /// `message`, and then each change to the agents' settings that still waits as the run resumes.
    pub(super) fn with_waiting_settings(&self, mut message: String) -> String {
        if self.checkpoint_waits {
            message.push_str(" Bruk couldn't verify the saved settings. You'll be asked to review any pending changes before an agent loads them.");
        }
        for waiting in self.waiting_settings() {
            message.push_str(&format!(" {}", waiting.cause()));
            if !waiting.change.files.is_empty() {
                message.push_str(&format!(": {}", waiting.change.listed()));
            }
            message.push_str(match waiting.dir {
                Some(_) => ". That lane asks for Keep or Undo before its next agent step.",
                None => ". The run asks for Keep or Undo before its next agent step.",
            });
        }
        message
    }

    /// The run as it goes on once someone keeps what its step changed in the agents' settings
    /// (Keep), or puts those files back as they were before that step (Undo): no longer waiting
    /// for the change (BRUK-154). Other changes still wait. An error says what couldn't be put
    /// back, and the run waits as it was.
    pub(crate) fn settle_settings(&self, undo: bool) -> Result<HeldRun, String> {
        let mut run = self.clone();
        let reviewed = self.settings_to_review();
        let resume = run.record.resume.as_mut();
        let Some((pending, working_dir)) = resume.zip(reviewed).and_then(|(resume, index)| {
            let pending = resume.take_settings_change(index)?;
            // One made in a writing lane's copy is undone there (BRUK-176).
            let dir = pending.dir_or(&resume.working_dir).to_path_buf();
            Some((pending, dir))
        }) else {
            return Err(format!(
                "Run #{} has no change to the agents' settings to keep or undo",
                self.saved.run_number
            ));
        };
        if undo {
            self.undo_settings(&pending, &working_dir)?;
        }
        run.record.settings_changed = false;
        Ok(run)
    }

    fn undo_settings(&self, pending: &StepSettingsChange, dir: &Path) -> Result<(), String> {
        pending.change.undo(dir).map_err(|problems| {
            let number = self.saved.run_number;
            format!(
                "Run #{number} couldn't undo the change: {problems} {}",
                undone_so_far(&pending.change, dir)
            )
        })
    }
}

/// Whether `dir` is surely the copy lane `lane` works in around `step`. An older record has only the
/// copies' folders, each named for its block's path and its lane, with a number from 2 when an
/// earlier copy has the name. Names of different lanes can read the same, so the lane has to be in
/// the step's path, and no other copy may have a name that could be its.
fn is_only_copy_of(resume: &RunResume, step: &HeldStep, lane: &str, dir: &Path) -> bool {
    let ids = step.path.ids();
    (1..ids.len()).filter(|&at| ids[at] == lane).any(|at| {
        let base = format!("{LANE_COPY_PREFIX}{}", ids[..=at].join("-"));
        let named = |dir: &Path| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&base))
                .is_some_and(|rest| {
                    rest.is_empty()
                        || rest
                            .strip_prefix('-')
                            .is_some_and(|number| number.parse::<u32>().is_ok())
                })
        };
        named(dir)
            && resume
                .lane_copies
                .iter()
                .all(|copy| copy == dir || !named(copy))
    })
}

/// Which files are as they were before `change`, after an Undo that couldn't put every one back. The
/// change still waits, and Undo can be tried again.
fn undone_so_far(change: &factory_types::AgentSettingsChange, dir: &Path) -> String {
    let back: Vec<_> = change
        .restored_paths(dir)
        .into_iter()
        .map(|path| format!("`{path}`"))
        .collect();
    let back = if back.is_empty() {
        "No file is as before the change yet".to_owned()
    } else {
        format!("As before the change now: {}", back.join(", "))
    };
    format!("{back}. The run still waits for Keep or Undo.")
}

/// What a run held before step `before` for a change to the agents' settings says, naming the
/// step that changed them and the files, and what Keep and Undo do.
pub(super) fn settings_message(before: &str, pending: &StepSettingsChange) -> String {
    let instructions = format!(
        "No later session loads them until you agree. Keep goes on from step '{before}' with the change; Undo puts those files back as they were before that step, then goes on."
    );
    let cause = pending.cause();
    let message = if pending.change.files.is_empty() {
        format!(
            "{cause}. Review the settings before step '{before}'. Keep continues with the current settings. Undo restores any changes Bruk could check, then continues."
        )
    } else {
        format!("{cause}: {}. {instructions}", pending.change.listed())
    };
    pending.change.with_limit_notes(message)
}

/// Goes on with held run `run_id`, held for what a step changed in the agents' settings, hooks or
/// rules (BRUK-154), with the change: Keep.
pub fn keep_held_run_settings(run_id: &str) {
    settle_held_run_settings(run_id, false);
}

/// Puts back the files a step of held run `run_id` changed in the agents' settings, hooks or rules
/// as they were before that step, then goes on with the run (BRUK-154): Undo.
pub fn undo_held_run_settings(run_id: &str) {
    settle_held_run_settings(run_id, true);
}

fn settle_held_run_settings(run_id: &str, undo: bool) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some(run) = held_runs().with_untracked(|held| held.runs.get(run_id).cloned()) else {
        return;
    };
    let Some(reviewed) = run.reviewed_settings() else {
        return;
    };
    run.try_kept_sign_outs_again();
    let locked = core().with_untracked(|core| run.locked_step(core));
    if let Some((step, lock)) = locked {
        log::warn!(target: "bruk::workflow",
            "workflow.run.resume_refused run_id={run_id} reason=agent_locked state={:?}", lock_state(&lock));
        let message = run.locked_message(&step.title, &lock);
        shell().update(|shell| shell.status_message = Some(message));
        return;
    }
    let run_number = run.saved.run_number;
    // Nothing is changed yet, so a decision is always about the checkpoint it is checked against.
    let prepared = run
        .settle_settings(false)
        .and_then(|settled| prepare_resume(settled, Some(reviewed)));
    let revision = prepared.as_ref().ok().map(PreparedResume::revision);
    // Which change, without its path or contents. A checkpoint is left with one decision at most, so
    // its revision tells apart two visits to a step that changed the same files.
    let lane = reviewed.lane.as_deref().unwrap_or_default();
    let change_id = factory_workflow_runtime::audit::sha256(format!(
        "{run_id}\0{}\0{}\0{lane}\0{}",
        revision_text(revision),
        reviewed.step,
        reviewed.change.paths().collect::<Vec<_>>().join("\0")
    ));
    let (outcome, status) = if undo {
        (
            "Undid the change",
            reviewed
                .change
                .with_limit_notes(format!("Undo finished and run #{run_number} resumed.")),
        )
    } else {
        (
            "Kept the change",
            format!("Kept the agents' settings change and resumed run #{run_number}"),
        )
    };
    let settlement = Settlement {
        outcome,
        status,
        undo,
        revision,
        change_id,
        in_lane: reviewed.dir.is_some(),
    };
    settlement.record(run_id, "requested");
    // Everything that can refuse to go on does so before a file is put back: its project,
    // checkpoint, folders and the change itself. No worker can have the run meanwhile, which its
    // lock sees to before any of its folders is looked at. The checkpoint keeps the change until
    // the runner has the run again, so a run that stops in between asks about it again.
    let prepared = prepared.and_then(|prepared| {
        let claim = prepared
            .claim_workspace()
            .map_err(|err| format!("Run #{run_number} can't go on: {err}"))?;
        let settled = prepared
            .check_settings(reviewed, undo)
            .and_then(|()| match undo {
                true => {
                    let resume = run.record.resume.as_ref().expect("reviewed settings");
                    run.undo_settings(reviewed, reviewed.dir_or(&resume.working_dir))
                }
                false => Ok(()),
            });
        // A process forked meanwhile can keep the file open.
        let unlocked = claim.unlock();
        settled?;
        unlocked.map_err(|_| "Cannot release workflow lease")?;
        Ok(prepared)
    });
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(err) => {
            settlement.refused(run_id, true);
            shell().update(|shell| shell.status_message = Some(err));
            return;
        }
    };
    batch(|| {
        held_runs().update(|held| {
            held.runs.remove(run_id);
        });
        prepared.start(Some(settlement));
    });
}

/// A checkpoint's revision for a log or the audit record, when there is one.
fn revision_text(revision: Option<u64>) -> String {
    revision.map_or_else(|| "unavailable".to_owned(), |revision| revision.to_string())
}

/// What someone decided about a change to the agents' settings a held run waited for, until the
/// runner has saved that the run goes on with it. Only then is the change settled: its Inbox item
/// closes, and the window, the log and the audit record say so (BRUK-924).
pub(crate) struct Settlement {
    outcome: &'static str,
    status: String,
    undo: bool,
    /// The revision of the checkpoint it was decided on. `None` when that couldn't be read.
    revision: Option<u64>,
    change_id: String,
    in_lane: bool,
}

impl Settlement {
    fn record(&self, run_id: &str, result: &'static str) {
        use crate::runs::audit;
        let event = match result {
            "requested" => audit::request("settings_decision", "hold"),
            _ => factory_workflow_runtime::audit::Observation::new(
                "settings_decision",
                "hold",
                result,
            ),
        };
        audit::record(
            run_id,
            event
                .field("choice", if self.undo { "undo" } else { "keep" })
                .field("revision", revision_text(self.revision)),
        );
    }

    /// The runner has the run again, and its checkpoint no longer has the change waiting.
    pub(crate) fn accepted(self, run_id: &str, run_number: u32) {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.settings_settled run_id={run_id} run_number={run_number} undo={} revision={} change_id={} in_lane={}",
            self.undo, revision_text(self.revision), self.change_id, self.in_lane
        );
        self.record(run_id, "confirmed");
        let mut closed = None;
        batch(|| {
            inbox().update(|inbox| closed = inbox.settle_held_run(run_id, self.outcome));
            shell().update(|shell| shell.status_message = Some(self.status));
        });
        close_notifications(closed.into_iter().collect());
    }

    /// The run's checkpoint no longer has the change waiting, but the run stopped before it went on.
    /// Its Inbox item says so from now on.
    pub(crate) fn saved(self, run_id: &str) {
        log::warn!(
            target: "bruk::workflow",
            "workflow.run.settings_settled_interrupted run_id={run_id} undo={} revision={} change_id={} in_lane={}",
            self.undo, revision_text(self.revision), self.change_id, self.in_lane
        );
        self.record(run_id, "confirmed");
    }

    /// What to add when the run didn't go on with it and still waits: Undo has been done by then.
    pub(crate) fn still_waits(&self) -> &'static str {
        if self.undo {
            " Undo had already put the files back. Choose it again to go on that way."
        } else {
            ""
        }
    }

    /// The run didn't go on with it. Its Inbox item stays while it is still `held`.
    pub(crate) fn refused(self, run_id: &str, held: bool) {
        log::warn!(
            target: "bruk::workflow",
            "workflow.run.settings_settle_failed run_id={run_id} undo={} revision={} change_id={} held={held}",
            self.undo, revision_text(self.revision), self.change_id
        );
        self.record(run_id, "failed");
        if !held {
            let mut closed = None;
            inbox().update(|inbox| closed = inbox.settle_held_run(run_id, "The run ended"));
            close_notifications(closed.into_iter().collect());
        }
    }
}
