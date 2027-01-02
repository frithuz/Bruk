//! Offline development example. The same frozen chart and scripted turns run
//! in the Dev image and the local test. No user-selected command or provider.
use super::*;
use factory_module_api::agent::{
    AgentEvent, PromptContent, PromptOutcome, PromptRequest, StopReason, UsageReport, UsageScope,
};
use factory_storage::{ArtifactAttempt, ArtifactVersion};
use std::{
    path::PathBuf,
    sync::{Condvar, Mutex},
};

pub(super) const FLOW: &str = include_str!("../../../../examples/artifacts/artifact-cycle.yaml");
const TURNS: &str = include_str!("../../../../examples/artifacts/turns.json");
const V1: &str = "Draft name normalization plan 1";
const V2: &str = "Draft name normalization plan 2";
const LIFETIME: i64 = 90 * 86_400;
type Check<T = ()> = Result<T, &'static str>;

#[derive(Clone, Default)]
pub(super) struct Agents {
    pub(super) collector: Option<workflow_events::Recorder>,
    pub(super) document: bool,
    reviewers: Arc<(Mutex<Vec<PathBuf>>, Condvar)>,
    #[cfg(test)]
    broken_plan: Option<&'static str>,
}

impl Agents {
    pub(super) fn for_collector(recorder: workflow_events::Recorder, document: bool) -> Self {
        Self {
            collector: Some(recorder),
            document,
            ..Default::default()
        }
    }

    pub(super) fn open(
        &self,
        start: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
    ) -> Arc<dyn AgentSession> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Turn {
            id: format!("artifact-session-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
            agents: self.clone(),
            start,
            callbacks,
        })
    }

    // A sequential dispatch would time out here. Check both reviewers' input
    // directories while both sessions still own their copies.
    fn rendezvous(&self, directory: &Path) -> Result<(), AgentError> {
        let (lock, ready) = &*self.reviewers;
        let mut paths = lock.lock().unwrap();
        paths.push(directory.into());
        ready.notify_all();
        let (paths, _) = ready
            .wait_timeout_while(paths, LIMIT / 2, |p| p.len() < 2)
            .unwrap();
        if paths.len() != 2 || paths[0] == paths[1] {
            return Err(AgentError::other("expected isolated parallel reviews"));
        }
        Ok(())
    }
}

struct Turn {
    id: String,
    agents: Agents,
    start: SessionStartRequest,
    callbacks: Arc<dyn AgentSessionCallbacks>,
}

fn turns() -> serde_json::Value {
    serde_json::from_str(TURNS).expect("embedded example turns")
}

impl AgentSession for Turn {
    fn session_id(&self) -> &str {
        &self.id
    }
    fn prompt(&self, request: PromptRequest, _: &CancelToken) -> Result<PromptOutcome, AgentError> {
        if self.agents.document {
            if !request.content.iter().any(|part| {
                matches!(part, PromptContent::Text { text } if text.contains("CREDENTIAL_CANARY"))
            }) {
                return Err(AgentError::other("missing credential control"));
            }
            self.callbacks
                .on_event(AgentEvent::message("ORDINARY_REPLY_CONTROL"));
            return Ok(PromptOutcome::new(StopReason::EndTurn));
        }
        let turns = turns();
        let (key, turn) = turns
            .as_object()
            .unwrap()
            .iter()
            .find(|(key, _)| {
                request.content.iter().any(|part| match part {
                    PromptContent::Text { text } => text.contains(key.as_str()),
                    _ => false,
                })
            })
            .ok_or_else(|| AgentError::other("unrecognized example prompt"))?;
        let reply = turn["reply"].as_str().unwrap();
        let error = || AgentError::other("wrong example inputs");
        if key != V1 && key != V2 {
            let [input] = self.start.additional_dirs.as_slice() else {
                return Err(error());
            };
            let review = key.starts_with("Inspect");
            let plan = fs::read_to_string(input.join("plan.json")).map_err(|_| error())?;
            if input.starts_with(&self.start.working_dir)
                || turns[if review { V1 } else { V2 }]["reply"] != plan
            {
                return Err(error());
            }
            if review {
                self.agents.rendezvous(input)?;
            } else if fs::read_to_string(input.join("expected")).map_err(|_| error())? != reply {
                return Err(error());
            }
        }
        #[cfg(test)]
        let reply = self.agents.broken_plan.unwrap_or(reply);
        self.callbacks.on_event(AgentEvent::message(reply));
        let mut usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(10)
            .with_output_tokens(2);
        if let Some(model) = turn["model"].as_str() {
            let model = if self.agents.collector.is_some() {
                if key.ends_with("pass 1") {
                    "claude-opus-4-6"
                } else {
                    "gpt-5.5"
                }
            } else {
                model
            };
            usage = usage.with_model(model);
        }
        if let Some(cost) = turn["cost_micros"].as_u64() {
            usage = usage
                .with_cost_micros(cost)
                .with_cost_is_estimate(turn["estimated"] == true);
        }
        Ok(PromptOutcome::new(StopReason::EndTurn).with_usage(usage))
    }

    fn cancel(&self) -> Result<(), AgentError> {
        Ok(())
    }
    fn close(&self) -> Result<(), AgentError> {
        Ok(())
    }
}

pub(super) fn press(app: &mut Headless, target: &'static str) -> Check {
    app.wait_for_within(target, LIMIT)
        .and_then(|()| app.press(target))
        .map_err(|_| target)
}

fn start(app: &mut Headless, last: &'static str) -> Check {
    for target in ["id:sidebar-workflows-1", "id:wfo-row-artifact-cycle", last] {
        press(app, target)?;
    }
    Ok(())
}

// The producer can show a preview before the reviewers finish. The gate replaces
// that panel, and resuming a held gate can replace it again. Let the run park
// and apply its last redraw before interacting with the review's files.
fn wait_for_review(app: &mut Headless, work: &factory_store::WorkInFlight) -> Check {
    app.wait_for_within("id:wf-approve-gate-btn", LIMIT)
        .map_err(|_| "review gate")?;
    work.wait_until_idle(LIMIT).map_err(|_| "background work")?;
    app.settle();
    Ok(())
}

pub(super) fn saved(desktop: &Desktop, expected: RunExecutionState) -> Check<String> {
    let event = desktop
        .events
        .wait_for(LIMIT, |e| matches!(e, AppEvent::RunSaved { .. }))
        .map_err(|_| "no saved run")?;
    desktop
        .work
        .wait_until_idle(LIMIT)
        .map_err(|_| "background work")?;
    match event {
        AppEvent::RunSaved {
            number: 1,
            status,
            run_id,
        } if status == expected => Ok(run_id),
        _ => Err("unexpected workflow result"),
    }
}

pub(super) fn exercise(
    launch: &Launch,
    mut desktop: Desktop,
    probe: Option<&workflow_events::Probe>,
    archive: Option<&archive::Probe>,
) -> Check {
    let profile = launch.profile().ok_or("missing profile")?;
    let home = profile.home();
    let open = || ProjectDatabase::open_profile(profile).map_err(|_| "open");
    // A simulated restart can leave the host alive in background work.
    // Close each SDK connection with module.shutdown before mounting the next.
    let shutdown = |desktop: &Desktop| -> Check {
        if archive.is_some() {
            desktop.mounted.modules.current().ok_or("host")?.shutdown();
        }
        Ok(())
    };
    let restart = || {
        if let Some(archive) = archive {
            return archive.restart(launch);
        }
        let agents = probe
            .map(|p| Agents::for_collector(p.recorder.clone(), false))
            .unwrap_or_default();
        mount(launch, Offline::Artifacts(agents), false, false)
    };
    let app = &mut desktop.app;
    start(app, "id:wfo-inspector-run")?;
    press(app, "id:wfo-run-start")?;
    wait_for_review(app, &desktop.work)?;
    press(app, "role:button[Preview plan · v1]")?;
    app.wait_for("text:/PRIVATE-draft/")
        .map_err(|_| "first draft")?;
    app.press_key("mod+i").map_err(|_| "open Inbox")?;
    if probe.is_some() {
        app.wait_for("id:inbox-note-input")
            .map_err(|_| "review note")?;
        app.paste(
            "id:inbox-note-input",
            &nsh_core::PasteEvent::new("NOTE_CANARY"),
        )
        .map_err(|_| "review note")?;
    }
    press(app, "id:inbox-request-changes")?;
    // Submitting a review takes us back to that exact gate. Wait
    // for the new request before revisiting the Inbox for version 2.
    app.wait_for_within(
        "id:rp-request >> nth=0 >> text:/Your review is needed/",
        LIMIT,
    )
    .map_err(|_| "revised plan")?;
    app.press_key("mod+i").map_err(|_| "open revised plan")?;
    press(app, "role:button[Compare plan · v2 with previous version]")?;
    for text in ["text:/PRIVATE-draft/", "text:/PRIVATE-approved/"] {
        app.wait_for(text).map_err(|_| "compare drafts")?;
    }
    app.press_key("o").map_err(|_| "open run")?;
    app.wait_for("id:wf-artifact-0-compare")
        .map_err(|_| "second review")?;
    app.press_key("mod+.").map_err(|_| "pause")?;
    let run = saved(&desktop, RunExecutionState::Paused)?;
    if let Some(probe) = probe {
        probe.paused(&mut desktop, &home.projects_dir().join("fixture"))?;
    }
    shutdown(&desktop)?;
    drop(desktop);
    let folder = home.run_dir(&run);
    let worktree = folder.join("worktree");
    let held = open()?
        .artifact_versions(1, &run)
        .map_err(|_| "held versions")?;
    let plan = held
        .iter()
        .rev()
        .find(|v| v.name == "plan")
        .ok_or("missing plan")?;
    if !worktree.join(".git").is_file()
        || held.len() != 4
        || open()?
            .sweep_artifacts(plan.created_at_ms / 1000 + 2 * LIFETIME)
            .map_err(|_| "held sweep")?
            != 0
    {
        return Err("held files");
    }
    let file = home.artifacts_dir().join(&plan.version_id);
    let original = fs::read_to_string(&file).map_err(|_| "held plan")?;
    let backup = home.root().join("original");
    let corrupt = || {
        fs::rename(&file, &backup).map_err(|_| "save original")?;
        fs::write(&file, original.replace("F1", "F9")).map_err(|_| "corrupt test copy")
    };
    let restore = || fs::rename(&backup, &file).map_err(|_| "restore plan");
    let mut desktop = restart()?;
    let app = &mut desktop.app;
    app.press_key("mod+i").map_err(|_| "reopen Inbox")?;
    let gate = open()?
        .artifact_attempts(1, &run)
        .map_err(|_| "reviews")?
        .pop()
        .and_then(|a| a.review)
        .ok_or("held gate")?;
    app.press(&format!("id:inbox-row-{}", gate.gate_id))
        .map_err(|_| "select held review")?;
    app.wait_for("id:inbox-artifact-0-compare")
        .map_err(|_| "held review")?;
    corrupt()?;
    press(app, "id:inbox-approve-review")?;
    // The viewer checks independently. Wait for the actual submission
    // to reject this version before we restore the original.
    app.wait_for("id:review-feedback >> text:/required file could not be verified/")
        .map_err(|_| "held review verification")?;
    if open()?
        .workflow_journal(1, &run)
        .map_err(|_| "read review")?
        .ok_or("missing review")?
        .checkpoint()
        .host()
        .gate_answers
        .contains_key(&gate.gate_id)
    {
        return Err("queued corrupted plan");
    }
    app.wait_for("Cannot verify artifact")
        .map_err(|_| "Inbox accepted corrupt plan")?;
    restore()?;
    press(app, "id:inbox-artifact-refresh")?;
    start(app, "id:wfo-recent-run-1")?;
    press(app, "id:wf-header-pause")?;
    let db = open()?;
    app.wait_until("resumed review", LIMIT, |_| {
        db.workflow_journal(1, &run)
            .ok()
            .flatten()
            .is_some_and(|j| {
                j.issued()
                    .iter()
                    .any(|r| gate.gate_id.ends_with(&r.work.attempt))
            })
    })
    .map_err(|_| "reissue held gate")?;
    wait_for_review(app, &desktop.work)?;
    // The reissued gate and the asynchronously verified files can
    // appear on different frames. Corrupt the copy only once this
    // review is ready to take a press, so we exercise the second check.
    let ready = |screen: &nsh_testing::Screen| {
        screen.matches("id:wf-artifact-0-compare").unwrap_or(false)
            && screen.enabled("id:wf-approve-gate-btn").unwrap_or(false)
    };
    app.wait_until("resumed approval", LIMIT, ready)
        .map_err(|_| "resumed approval")?;
    corrupt()?;
    app.press("id:wf-approve-gate-btn")
        .map_err(|_| "corrupted approval")?;
    app.wait_for("Cannot verify artifact")
        .map_err(|_| "run accepted corrupt plan")?;
    restore()?;
    press(app, "id:wf-artifact-refresh")?;
    app.wait_until("restored plan", LIMIT, ready)
        .map_err(|_| "restored plan")?;
    press(app, "id:wf-approve-gate-btn")?;
    if saved(&desktop, RunExecutionState::Succeeded)? != run {
        return Err("run changed");
    }
    if let Some(probe) = probe {
        probe.finished(&mut desktop, &db, &run)?;
    }
    if let Some(archive) = archive {
        archive.publish(&mut desktop, &db, &run)?;
    }
    shutdown(&desktop)?;
    drop(desktop);
    if worktree.exists() {
        return Err("worktree cleanup");
    }
    if folder.exists() {
        fs::remove_dir_all(&folder).map_err(|_| "log cleanup")?;
    }
    drop(db);
    let mut history = restart()?;
    let db = open()?;
    if let Some(archive) = archive {
        archive.recover(&mut history, &db)?;
    }
    let result = verify(&mut history.app, &db, &run, archive.is_some());
    shutdown(&history)?;
    result
}

// Bind the example's short labels to opaque IDs by producer and attempt.
// Comparing by digest alone would conflate each baseline with its answer.
fn check_attempts(
    attempts: &[ArtifactAttempt],
    versions: &[ArtifactVersion],
    steps: &[factory_workflows::RunStepDetail],
    expected: &serde_json::Value,
) -> Check {
    let visits = expected["attempts"].as_array().ok_or("expected attempts")?;
    let digests = expected["sha256"].as_object().ok_or("expected digests")?;
    if visits.len() != attempts.len() || digests.len() != versions.len() {
        return Err("attempt or version count");
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut labels = std::collections::BTreeMap::new();
    for (attempt, visit) in attempts.iter().zip(visits) {
        let step = attempt
            .row
            .and_then(|row| steps.get(row))
            .ok_or("missing step")?;
        let progress = &step.progress;
        if progress.tokens_used != visit["tokens"].as_u64().unwrap_or(0)
            || progress.cost_micros != visit["cost_micros"].as_u64().unwrap_or(0)
            || progress.cost_is_estimate != (visit["estimated"] == true)
        {
            return Err("usage attributed to the wrong attempt");
        }
        let choice = attempt.review.as_ref().and_then(|r| r.choice.as_deref());
        if !ids.insert(&attempt.attempt)
            || attempt.outcome != factory_storage::ArtifactOutcome::Completed
            || visit["invoke"] != attempt.invocation
            || visit["group"].as_str() != attempt.scope.group.as_deref()
            || visit["choice"].as_str() != choice
            || step.gate_id.as_ref() != attempt.review.as_ref().map(|r| &r.gate_id)
            || attempt.exit_code != Some(visit["exit"].as_i64().unwrap_or(0))
        {
            return Err("visit order, outcome or decision");
        }
        let inputs = attempt
            .scope
            .inputs
            .as_ref()
            .ok_or("missing input bindings")?;
        if inputs.len() != visit["inputs"].as_object().map_or(0, |v| v.len())
            || attempt.outputs.len() != visit["outputs"].as_object().map_or(0, |v| v.len())
        {
            return Err("unexpected files");
        }
        for (name, id) in inputs {
            let label = visit["inputs"][name].as_str().ok_or("unknown input")?;
            if labels.get(label) != Some(&id) {
                return Err("wrong version supplied");
            }
        }
        for (name, id) in &attempt.outputs {
            let label = visit["outputs"][name].as_str().ok_or("unknown output")?;
            let version = versions
                .iter()
                .find(|v| v.version_id == *id)
                .ok_or("missing output")?;
            if version.name != *name
                || version.attempt != attempt.attempt
                || version.invocation != attempt.invocation
                || digests[label] != version.sha256
                || labels.insert(label, id).is_some()
            {
                return Err("output identity or digest");
            }
        }
    }
    if labels.len() != versions.len() {
        return Err("unbound versions");
    }
    Ok(())
}

fn verify(app: &mut Headless, db: &ProjectDatabase, run: &str, export: bool) -> Check {
    let record = db
        .get_workflow_run_by_id(run)
        .map_err(|_| "read run")?
        .ok_or("saved run")?;
    let binding = record.view.accounts.as_ref().ok_or("missing accounts")?;
    let provider = AgentProviderId::from_static("fixture");
    let selected = binding.selected(&provider).ok_or("missing fixture login")?;
    if selected.name != "Work"
        || binding.dispatches.is_empty()
        || binding.dispatches.iter().any(|d| &d.account != selected)
    {
        return Err("wrong account in saved history");
    }
    let mut versions = db.artifact_versions(1, run).map_err(|_| "read versions")?;
    let attempts = db.artifact_attempts(1, run).map_err(|_| "read attempts")?;
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../../../../examples/artifacts/expected.json"))
            .map_err(|_| "example expectations")?;
    if expected["usage"] != json!(record.view.usage) {
        return Err("usage coverage");
    }
    check_attempts(&attempts, &versions, &record.view.steps, &expected)?;
    // A declared reply must remain in its verified file. In particular, the
    // transcript and ordinary run events must not outlive it as a second copy.
    let events = db.list_run_events(run).map_err(|_| "read event history")?;
    if events.is_empty()
        || events
            .iter()
            .any(|e| e.event_json.contains("PRIVATE-") || e.event_json.contains(&selected.id))
        || json!(record.view).to_string().contains("PRIVATE-")
        || record.summary.contains("PRIVATE-")
    {
        return Err("missing or unredacted run history");
    }
    let cutoff = record.finished_at.ok_or("finish time")? + LIFETIME;
    if db.sweep_artifacts(cutoff - 1).map_err(|_| "early sweep")? != 0 {
        return Err("early expiry");
    }
    for file in &versions {
        let id = &file.version_id;
        if db.read_artifact(1, run, id).is_err()
            || db.read_artifact(2, run, id).is_ok()
            || db.read_artifact(1, "other", id).is_ok()
        {
            return Err("artifact availability or isolation");
        }
    }
    start(app, "id:wfo-recent-run-1")?;
    app.press_key("mod+2").map_err(|_| "route map")?;
    let description = factory_workflows::run_description::Description::from_view(&record.view);
    let plan = factory_workflows::run_description::map::Plan::new(&record.view, &description);
    let mut show = |attempt: &ArtifactAttempt, button: &'static str, needle: &str| -> Check {
        let row = attempt.row.ok_or("missing history row")?;
        let visit = description.at_row(row).ok_or("unknown history step")?;
        let step = &description.steps[visit.step];
        let stop = plan
            .stops
            .iter()
            .position(|stop| stop.key == step.key)
            .ok_or("missing route stop")?;
        app.press(&format!("id:rp-route-stop-{stop}"))
            .map_err(|_| "history step")?;
        let index = step
            .visits
            .iter()
            .position(|&i| description.visits[i].id == visit.id)
            .ok_or("missing try")?;
        app.press(&format!("id:rp-try-{index}"))
            .map_err(|_| "history try")?;
        press(app, button)?;
        app.wait_for(needle).map_err(|_| "history preview")
    };
    let mut reports = attempts.iter().filter(|a| a.outputs.contains_key("report"));
    show(
        reports.next().ok_or("failed check")?,
        "role:button[Preview report · v1]",
        "text:/transient/",
    )?;
    show(
        reports.next().ok_or("retry")?,
        "role:button[Preview report · v2]",
        "text:/slices/",
    )?;
    let approval = attempts
        .iter()
        .find(|a| {
            a.review
                .as_ref()
                .is_some_and(|r| r.choice.as_deref() == Some("approve"))
        })
        .ok_or("approval")?;
    show(
        approval,
        "role:button[Preview plan · v2]",
        "text:/PRIVATE-approved/",
    )?;
    if export {
        archive::offline(app, db.profile().ok_or("profile")?.home().root(), &versions)?;
    }
    if db.sweep_artifacts(cutoff).map_err(|_| "expiry")? != versions.len() {
        return Err("expiry count");
    }
    let dir = db
        .profile()
        .ok_or("fixture profile")?
        .home()
        .artifacts_dir();
    for file in &mut versions {
        file.expired_at = Some(cutoff);
        if dir.join(&file.version_id).exists() || db.read_artifact(1, run, &file.version_id).is_ok()
        {
            return Err("expired bytes");
        }
    }
    if db
        .artifact_versions(1, run)
        .map_err(|_| "expired versions")?
        != versions
        || db
            .artifact_attempts(1, run)
            .map_err(|_| "expired history")?
            != attempts
    {
        return Err("metadata changed during expiry");
    }
    press(app, "id:wf-artifact-refresh")?;
    for detail in ["Local file expired", "Approved · Required · plan"] {
        app.wait_for(detail).map_err(|_| detail)?;
    }
    let digest = expected["sha256"]["plan2"]
        .as_str()
        .ok_or("approved digest")?;
    app.wait_for(&format!("SHA-256 {digest}"))
        .map_err(|_| "expired digest")
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_workflows::StepTranscriptEntry;

    fn setup(root: &Path, agents: Agents) -> (Launch, Desktop) {
        let launch = Launch::isolated_dev(root, None).unwrap();
        let profile = launch.profile().unwrap();
        let repo = profile.home().projects_dir().join("fixture");
        let provider = Offline::Artifacts(agents);
        prepare_fixture(profile, &repo, &provider).unwrap();
        let desktop = mount(&launch, provider, false, false).unwrap();
        (launch, desktop)
    }

    #[test]
    fn artifact_cycle_survives_restart_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let (launch, desktop) = setup(dir.path(), Agents::default());
        exercise(&launch, desktop, None, None).unwrap();
    }

    #[test]
    fn missing_and_invalid_required_outputs_take_on_error() {
        for reply in ["", "{}"] {
            let dir = tempfile::tempdir().unwrap();
            let (launch, mut desktop) = setup(
                dir.path(),
                Agents {
                    broken_plan: Some(reply),
                    ..Agents::default()
                },
            );
            start(&mut desktop.app, "id:wfo-inspector-run").unwrap();
            press(&mut desktop.app, "id:wfo-run-start").unwrap();
            let run = saved(&desktop, RunExecutionState::Failed).unwrap();
            let db = ProjectDatabase::open_profile(launch.profile().unwrap()).unwrap();
            assert!(db.artifact_versions(1, &run).unwrap().is_empty());
            let record = db.get_workflow_run_by_id(&run).unwrap().unwrap();
            assert_eq!(record.summary, "Failed 'Local artifact cycle' at step 1");
            let failure = record.view.steps[0].transcript.last();
            assert!(
                matches!(failure, Some(StepTranscriptEntry::Failure { message, .. })
                    if message.ends_with("Required output unavailable or invalid.")),
                "unexpected final entry {failure:?} for reply {reply:?}"
            );
        }
    }
}
