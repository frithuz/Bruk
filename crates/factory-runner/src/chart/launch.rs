use super::*;
use factory_workflows::frozen::Frozen;

pub fn spawn(
    request: WorkflowRunRequest,
    launch: Launch,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    spawn_with_control(request, launch, RunControlHandle::new())
}

pub(super) fn spawn_with_control(
    request: WorkflowRunRequest,
    launch: Launch,
    control: RunControlHandle,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    let worker = control.clone();
    let resumed = launch.journal.is_some();
    let mut trace = trace::Trace::start(&request, launch.journal.as_ref());
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("run-{}", request.run_id.escape_debug()))
        .spawn(move || {
            // Keep the host available until interruption/error spans close,
            // including in standalone mode where the request is its last owner.
            let _modules = request.agent_modules.clone();
            let run_id = request.run_id.clone();
            let _run = factory_logging::Interval::run(&run_id);
            let initial = (!resumed && launch.store.captures_audit())
                .then(|| (launch.store.clone(), launch.frozen.digest.clone()));
            if let Err(message) = execute(request, launch, worker.clone(), &tx, &mut trace) {
                // A failed answer checkpoint leaves the last saved round
                // open. Preserve its recovery controls and workspace.
                let waiting = !worker.shared.questions.lock().expect("questions").is_empty();
                if let Some((store, digest)) = initial
                    && store.launch_failed(&run_id, &digest).is_err()
                {
                    log::error!(target: "bruk::workflow", "audit.launch_write_failed");
                }
                if worker.is_interrupted() {
                    trace.suspend(End::Interrupted);
                } else if resumed || waiting {
                    trace.suspend(End::Failure);
                } else {
                    trace.finish(End::Failure);
                }
                // The error may contain provider, command or checkout text.
                log::error!(target: "bruk::workflow",
                    "workflow.run.unavailable run_id={} reason=runner_error interrupted={}",
                    run_id.escape_debug(), worker.is_interrupted());
                if !worker.is_interrupted() {
                    let _ = tx.send(RunnerEvent::RunFinished {
                        workflow_started: false,
                        failed_step_index: None,
                        status: if worker.is_paused() || waiting { RunExecutionState::Interrupted } else { RunExecutionState::Failed },
                        total_duration_ms: 0,
                        total_tokens: 0,
                        total_cost_micros: 0,
                        cost_is_estimate: false,
                        estimated_cost_micros: 0,
                        cost_unreported: false,
                        summary: if let Some(pause)=worker.storage_pause() {
                            format!("{} Bruk couldn’t save the checkpoint. Recovery is required. Check the work before retrying.",pause.message())
                        } else if worker.is_paused() {
                            format!("Pause could not be saved. Review the run before continuing. {message}")
                        } else { message.clone() },
                        error: Some(message),
                    });
                }
            } else if worker.is_interrupted() {
                trace.suspend(End::Interrupted);
            }
        })
        .expect("failed to start workflow runner");
    (control, rx)
}

fn inputs(frozen: &Frozen, request: &WorkflowRunRequest) -> Result<Value, String> {
    let mut values = json!({});
    for (name, param) in &frozen.workflow.document()?.metadata().inputs {
        let Some(raw) = request.inputs.get(name) else {
            continue;
        };
        values[name] = match param.r#type.as_str() {
            "issue" | "pull_request" => {
                let mut item = json!({"prompt":raw});
                let prefix = format!("{name}.");
                for (key, v) in &request.inputs {
                    if let Some(k) = key.strip_prefix(&prefix) {
                        item[k] = if k == "number" {
                            json!(v.parse::<u64>().map_err(|_| "Invalid issue number")?)
                        } else {
                            json!(v)
                        };
                    }
                }
                item
            }
            "string" => json!(raw),
            _ => serde_json::from_str(raw)
                .map_err(|_| format!("Invalid {} input '{name}'", param.r#type))?,
        }
    }
    if let Some(title) = request.inputs.get(factory_workflows::RUN_TITLE_INPUT) {
        values["run"] = json!({"title":title});
    }
    Ok(values)
}

fn execute(
    mut request: WorkflowRunRequest,
    launch: Launch,
    control: RunControlHandle,
    live: &mpsc::Sender<RunnerEvent>,
    trace: &mut trace::Trace,
) -> Result<(), String> {
    let lease = crate::recovery::worker_lease(&request)?;
    let Launch {
        frozen,
        mut registry,
        journal,
        store,
        task,
        input_keys,
    } = launch;
    let resumed = journal.is_some();
    let mut logs = events::Logs::prepare(
        &frozen,
        &request.run_id,
        &mut registry,
        journal.as_ref(),
        trace,
    );
    let retried = request
        .resume
        .as_ref()
        .is_some_and(RunResume::retries_failed_step);
    let mut settings_before = 0;
    let (mut session, mut host, mut journal) = if let Some(journal) = journal {
        journal.verify()?;
        let saved = journal.checkpoint();
        if !(matches!(
            journal.phase(),
            Phase::Held | Phase::Paused | Phase::Running
        ) && !retried
            || journal.phase() == Phase::Failed && retried)
            || !journal.issued().is_empty()
            || saved.run_id() != request.run_id
            || saved.host().work_key != request.work_key
            || saved.frozen() != &frozen
        {
            return Err("Run needs an explicit recovery decision or has already ended".into());
        }
        let session = saved.restore(&registry)?;
        let mut host = saved.host().clone();
        if host.pull_request.is_some() {
            // Whether its worktree needs checking is the checkpoint's to say.
            request.pull_request.clone_from(&host.pull_request);
        }
        settings_before = host.pending_settings.len();
        if let Some(accounts) = &host.accounts {
            if Some(accounts) != request.access.accounts() {
                return Err("The saved account selection has changed. Reopen the run.".into());
            }
        } else {
            host.accounts = request.access.accounts().cloned();
        }
        let session = if retried {
            retry::rewind(session, &registry, &mut host)?
        } else {
            session
        };
        if let Some(resume) = &request.resume {
            if !retried {
                // A held file review is accepted only in the sealed
                // checkpoint transaction. A stale run view cannot supply
                // or replace a decision for the same occurrence.
                for (gate, answer) in &resume.gate_answers {
                    if (host.review_seals.contains_key(gate)
                        || session.execution.history().iter().any(|visit| {
                            visit.work.review_id().is_some()
                                && visit.work.gate_id().as_ref() == Some(gate)
                        }))
                        && host.gate_answers.get(gate) != Some(answer)
                    {
                        return Err("The saved file review has changed".into());
                    }
                    host.gate_answers.insert(gate.clone(), answer.clone());
                }
            }
            host.pending_settings = resume.waiting_settings().cloned().collect();
        }
        host.held_reason = None;
        request.validate_workspace(&host)?;
        if host.working_dir.as_os_str().is_empty() {
            // A preflight hold has no workspace. Build lanes only after the
            // retry obtains the checkout, using the actual working directory.
            host.lane_state = None;
        }
        request.resume = (!host.working_dir.as_os_str().is_empty()).then(|| resume_info(&host));

        (session, host, journal)
    } else {
        if request.resume.is_some() {
            return Err("Missing workflow checkpoint".into());
        }
        let values = inputs(&frozen, &request)?;
        let mut session = Session::start(frozen, &registry, &request.run_id, values, 0)?;
        let host = HostState {
            accounts: request.access.accounts().cloned(),
            workflow_logs: logs
                .as_ref()
                .and_then(|events| events.freeze(session.execution.frozen(), &request)),
            trace: trace.state.clone(),
            task,
            input_keys,
            work_key: request.work_key.clone(),
            inputs: request.inputs.clone(),
            issue_key: request.issue_key.clone(),
            pull_request: request.pull_request.clone(),
            checkout_retry: request.checkout_retry,
            ..Default::default()
        };
        let journal = Journal::start(&session, &host, &*store, &[])?;
        if let Some(events) = &mut logs {
            events.launched(&host, &mut session, journal.revision());
        }
        (session, host, journal)
    };
    session.execution.bind_artifact_store(store.clone());
    let mode = if retried {
        "retry"
    } else if resumed {
        "resume"
    } else {
        "start"
    };
    log::info!(target:"bruk::workflow",
        "workflow.machine.launch run_id={} mode={mode} revision={}",
        request.run_id.escape_debug(), journal.revision());
    let (tx, events) = crate::recording::EventSender::channel(journal.revision());
    if let Some(pause) = host.storage {
        let retry = store
            .output(&request.run_id)
            .ok_or(factory_workflows::output::Failure::Unavailable)
            .and_then(|sink| sink.retry(&request.run_id));
        match retry {
            Ok(()) => {
                host.storage = None;
                let _ = tx.send(RunnerEvent::Recorded {
                    fact: Box::new(factory_workflows::run_facts::RunFact::StorageV1 {
                        pause: None,
                    }),
                });
            }
            Err(reason) => control.pause_for_storage(
                &tx,
                factory_workflows::output::StoragePause { reason, ..pause },
            ),
        }
    }
    let root = request.runtime_root();
    fs::create_dir_all(&root).map_err(|e| format!("Cannot access the run directory: {e}"))?;
    let mut held = controls::preflight(&request, &session, &host)?;
    let mut failure = None;
    let checkout = if held.is_some() || control.is_paused() {
        request
            .resume
            .as_ref()
            .map(|r| resumed_checkout(r, root.join(RUN_DIFF_INDEX_FILE)))
            .transpose()?
            .unwrap_or_default()
    } else {
        let stage = trace.stage(Op::Checkout);
        let checkout = prepare_checkout(&request, &root, &control, &mut host.checkout_wait);
        if let Some(stage) = stage {
            stage.finish(match &checkout {
                Ok(_) if host.checkout_wait.is_some() => End::Held,
                Ok(_) => End::Success,
                Err(RunnerError::Stopped) => End::Cancelled,
                Err(_) => End::Failure,
            });
        }
        match checkout {
            Ok(prepared) => {
                host.checkout_attempts = None;
                prepared
            }
            Err(e @ RunnerError::PullRequestCheckout { attempts, .. }) => {
                host.checkout_attempts = Some(attempts);
                held = Some(Box::new(preflight_hold(
                    &[],
                    AgentStepRef {
                        step_id: String::new(),
                        title: "Pull request checkout".into(),
                        agent: StepAgent {
                            provider: request.default_provider.clone(),
                            model: None,
                        },
                    },
                    AgentHold {
                        needs_sign_in: false,
                        cause: e.to_string(),
                    },
                    vec![],
                )));
                PreparedCheckout::default()
            }
            Err(e) if request.resume.is_some() => return Err(e.to_string()),
            Err(e) => {
                failure = Some(e.to_string());
                PreparedCheckout::default()
            }
        }
    };
    if control.is_interrupted() {
        log::info!(target:"bruk::workflow",
            "workflow.machine.interrupted run_id={} stage=checkout", request.run_id.escape_debug());
        return Ok(());
    }
    host.working_dir = checkout.working_dir.clone();
    host.branch_name = checkout.branch_name.clone();
    host.is_isolated_worktree = checkout.is_isolated_worktree;
    host.diff_base_commit = checkout.diff_base.commit.clone();
    host.diff_base_snapshot = checkout.diff_base.snapshot.clone();
    if resumed {
        journal.commit(&session, &host, Phase::Running, &*store, &[])?;
        // A decision takes one change off the list, and nothing else does.
        log::info!(target:"bruk::workflow",
            "workflow.machine.resume_accepted run_id={} revision={} settings_before={settings_before} settings_after={}",
            request.run_id.escape_debug(), journal.revision(), host.pending_settings.len());
    }
    for (id, answer) in &host.gate_answers {
        control.keep_gate_decision(id, GateDecision::from(answer));
    }
    let diagram = history::diagram(&session, &registry)?;
    if resumed && request.resume.is_some() {
        let first = controls::next_work(&session, &host);
        let index = first
            .and_then(|w| {
                host.rows
                    .iter()
                    .find(|(_, id)| **id == w.id)
                    .map(|(&i, _)| i)
            })
            .unwrap_or(host.next_step_index);
        let _ = tx.send(RunnerEvent::RunResumed {
            step_index: index,
            node_path: first.map(|w| w.id.path.clone()).unwrap_or_default(),
            branch_name: host.branch_name.clone(),
            retried,
        });
        if retried && let Some(work) = first {
            let _ = tx.send(RunnerEvent::TranscriptAppended {
                step_index: index,
                node_path: work.id.path.clone(),
                entry: StepTranscriptEntry::Notice {
                    record: None,
                    message: RETRY_STEP_NOTICE.into(),
                },
            });
        }
    } else {
        let _ = tx.send(RunnerEvent::RunStarted {
            run_id: request.run_id.clone(),
            run_number: request.run_number,
            branch_name: host.branch_name.clone(),
            worktree_path: host.working_dir.clone(),
            is_isolated_worktree: host.is_isolated_worktree,
            steps: vec![],
        });
    }
    let started = Instant::now();
    let start_ms = host.elapsed_ms;
    let path = if held.is_none() && failure.is_none() {
        run_command_path(&request)
    } else {
        Default::default()
    };
    let usage = RunUsageTotals {
        tokens: host.usage.tokens,
        cost_micros: host.usage.spent_micros,
        cost_is_estimate: host.usage.cost_is_estimate,
        estimated_cost_micros: host.usage.estimated_micros,
        cost_unreported: host.usage.cost_unreported,
    };
    control
        .shared
        .steering_queue
        .lock()
        .expect("steering")
        .extend(
            host.steering
                .drain(..)
                .map(|(step, text)| SteeringNote { step, text }),
        );
    let env = StepEnv {
        store: Some(store.clone()),
        telemetry: None,
        waited_ns: 0,
        request: &request,
        control,
        tx: &tx,
        command_path: &path,
        working_dir: host.working_dir.clone(),
        branch_name: &checkout.branch_name,
        is_isolated_worktree: host.is_isolated_worktree,
        shared_working_dir: false,
        lane: None,
        diff_base: checkout.diff_base,
        secrets_cache: RunSecretsCache::new(),
        redactor: SecretRedactor::empty(),
        run_secrets: vec![],
        usage,
    };
    let mut lanes = match host.lane_state.take() {
        Some(saved) => {
            let mut lanes: ChartLanes = serde_json::from_value(saved)
                .map_err(|e| format!("Invalid lane workspace: {e}"))?;
            lanes.check_folders(&root, &host.working_dir, &host.lane_copies)?;
            lanes
        }
        None => ChartLanes::new(root, host.working_dir.clone()),
    };
    lanes.acknowledged_after_recovery();
    let mut d = Driver {
        logs,
        trace,
        diagram,
        lanes,
        env,
        session,
        host,
        journal,
        store: &*store,
        events,
        live,
        batch: vec![],
        after_commit: vec![],
        recording: Default::default(),
        waiting_reviews: Default::default(),
        running: BTreeMap::new(),
        started,
        start_ms,
        held,
        uncertain: false,
        fatal: None,
        failed_step_index: None,
        limit: request.parallel_steps,
    };
    // The initial save drains the title and diagram. Apply the same
    // display redaction as to later observations before that drain.
    let ready = d.held.is_none() && failure.is_none() && !d.env.control.is_paused();
    if ready && let Err(e) = preflight_workflow_secrets(&mut d.env, d.session.execution.frozen()) {
        failure = Some(e.to_string());
    }
    // A hold before preflight should neither read the keychain nor
    // publish unverified text. It can supply the same frozen words
    // on the first resume, before any step has started.
    if (!resumed || request.resume.is_none() || d.host.rows.is_empty())
        && ((ready && failure.is_none())
            || request.secret_resolver.is_none()
            || !crate::needs_environment(d.session.execution.frozen()))
    {
        let _ = d.env.tx.send(RunnerEvent::ChartStarted {
            diagram: d.diagram.clone(),
        });
    }
    d.save(Phase::Running)?;
    if ready && failure.is_none() && !d.env.control.is_paused() {
        if request.pull_request.is_some() && request.resume.is_none() {
            steps::emit_live_diffs(&d.env);
        }
        d.trace.executing(resumed);
        if let Err(error) = d.drive() {
            // As on interruption, a concurrent fork can temporarily
            // retain the file even after this worker has returned.
            lease
                .unlock()
                .map_err(|_| "Cannot release workflow lease")?;
            return Err(error);
        }
    }
    d.terminal(failure, lease)
}

impl Driver<'_> {
    fn terminal(&mut self, mut error: Option<String>, lease: std::fs::File) -> Result<(), String> {
        let stop = self.env.control.run_stop();
        if stop == Some(RunStop::Interrupt) {
            log::info!(target:"bruk::workflow",
                "workflow.machine.interrupted run_id={} stage=running", self.env.request.run_id.escape_debug());
            // All step workers have joined. A concurrent fork can still hold a
            // copy until exec, so release the lock explicitly before recovery.
            return lease
                .unlock()
                .map_err(|_| "Cannot release workflow lease".into());
        }
        self.flush_events()?;
        self.snapshot_lanes()?;
        let started = error.is_none() && !self.host.working_dir.as_os_str().is_empty();
        let failed = |message: &str| {
            let name = &self.env.request.workflow.name;
            let summary = match self.failed_step_index {
                Some(index) => factory_workflows::workflow_run::step_failure_summary(name, index),
                None => format!("Failed '{name}': {message}"),
            };
            (Phase::Failed, RunStatusEvent::Failed, summary)
        };
        let (phase, event, summary) = if let Some(message) = self.fatal.take() {
            failed(error.insert(message))
        } else if stop == Some(RunStop::Operator)
            || self.session.execution.status() == Status::Stopped
        {
            (
                Phase::Stopped,
                RunStatusEvent::Stopped,
                format!("Stopped '{}' by operator", self.env.request.workflow.name),
            )
        } else if self.uncertain {
            self.host
                .gate_answers
                .extend(self.env.control.kept_gate_answers());
            (
                Phase::Interrupted,
                RunStatusEvent::Interrupted,
                "A step has an uncertain outcome. Use Recover Run to check what happened.".into(),
            )
        } else if let Some(h) = self.held.take() {
            let summary = held_summary(&h);
            let held_as = h.held_as();
            self.host.held_reason = Some(h.state());
            self.host
                .gate_answers
                .extend(self.env.control.kept_gate_answers());
            let resume = started.then(|| {
                let mut r = resume_info(&self.host);
                r.next_step_index = h.before.index;
                r.held_at_step = h.step_status();
                r.settings_dirs = self.held_settings_dirs(&h.before.path);
                r
            });
            let report = RunHoldReport {
                checkout_attempts: self.host.checkout_attempts,
                before: h.before,
                blocked: h.blocked,
                hold: h.hold,
                ahead: h.ahead,
                quiet: h.quiet,
                quiet_subagents: h.quiet_subagents,
                signed_out: h.signed_out,
                moved: h.moved,
                settings_changed: h.settings_changed,
                merge_conflict: h.merge_conflict,
                resume,
            };
            let _ = self.env.tx.send(RunnerEvent::RunHeld {
                report: Box::new(report),
            });
            (Phase::Held, RunStatusEvent::Held(held_as), summary)
        } else if self.env.control.is_paused()
            && error.is_none()
            && self.session.execution.status() == Status::Active
        {
            self.host
                .gate_answers
                .extend(self.env.control.kept_gate_answers());
            (
                Phase::Paused,
                RunStatusEvent::Held(RunHold::Operator),
                self.host.storage.map_or_else(
                    || "Paused. This run is saved and can resume after you quit Bruk.".into(),
                    |pause| format!("Paused. {}", pause.message()),
                ),
            )
        } else if self.session.execution.status() == Status::Done && error.is_none() {
            (Phase::Completed, RunStatusEvent::Succeeded, {
                let count = self.host.rows.len();
                format!(
                    "Completed '{}' ({} step{})",
                    self.env.request.workflow.name,
                    count,
                    if count == 1 { "" } else { "s" }
                )
            })
        } else {
            self.offer_retry()?;
            let msg = error.get_or_insert_with(|| {
                let err = self.session.execution.error();
                err.and_then(|v| v["message"].as_str())
                    .map(String::from)
                    .or_else(|| err.map(Value::to_string))
                    .unwrap_or_else(|| "Workflow failed".into())
            });
            *msg = self.env.redactor.redact(msg);
            failed(msg)
        };
        if phase == Phase::Completed
            && let Some(url) = self
                .session
                .execution
                .output()
                .and_then(|value| value.get("pr_url"))
                .and_then(Value::as_str)
        {
            super::published(&self.env, url);
        }
        if started {
            crate::changes::observe(&self.env, crate::changes::Point::Terminal);
        }
        self.flush_events()?;
        let usage = &self.host.usage;
        let reason = match phase {
            Phase::Paused => "operator_pause",
            Phase::Interrupted => "missing_reply",
            Phase::Stopped => "operator_stop",
            Phase::Held if self.host.checkout_attempts.is_some() => "checkout",
            Phase::Held => "operational_hold",
            Phase::Completed => "final_state",
            Phase::Failed if self.session.execution.status() == Status::Error => "machine_error",
            _ => "preflight_error",
        };
        let status = end_status(self.env.request, event);
        let at = self.env.tx.now();
        let failure = self
            .failed_step_index
            .filter(|_| phase == Phase::Failed)
            .and_then(|i| self.host.rows.get(&i))
            .map(|work| self.recording.failure(work, at));
        let segment = RunnerEvent::Recorded {
            fact: Box::new(factory_workflows::run_facts::RunFact::SegmentEndV1 {
                at,
                failure,
                status,
            }),
        };
        self.batch
            .push(segment.to_history_json().map_err(|e| e.to_string())?);
        self.after_commit.push(segment);
        let end = RunnerEvent::RunFinished {
            workflow_started: started,
            failed_step_index: self.failed_step_index.filter(|_| phase == Phase::Failed),
            status,
            total_duration_ms: self.host.elapsed_ms,
            total_tokens: usage.tokens,
            total_cost_micros: usage.spent_micros,
            cost_is_estimate: usage.cost_is_estimate,
            estimated_cost_micros: usage.estimated_micros,
            cost_unreported: usage.cost_unreported,
            summary,
            error,
        };
        self.batch
            .push(end.to_history_json().map_err(|e| e.to_string())?);
        self.journal
            .commit(&self.session, &self.host, phase, self.store, &self.batch)?;
        self.committed();
        if phase == Phase::Paused && self.env.control.run_stop() == Some(RunStop::Operator) {
            self.batch.clear();
            return self.terminal(None, lease);
        }
        log::info!(target:"bruk::workflow",
            "workflow.machine.end run_id={} phase={phase:?} reason={reason} hold={:?} retryable={} revision={}",
            self.env.request.run_id.escape_debug(), self.host.held_reason,
            self.session.retry_point().is_some(), self.journal.revision());
        let outcome = match phase {
            Phase::Stopped => End::Cancelled,
            Phase::Interrupted => End::Interrupted,
            Phase::Completed => End::Success,
            Phase::Held | Phase::Paused => End::Held,
            _ => End::Failure,
        };
        self.trace.executed(outcome);
        if phase == Phase::Completed
            || (matches!(phase, Phase::Failed | Phase::Stopped)
                && !self.env.request.keep_failed_lane_copies
                && self.session.retry_point().is_none())
        {
            let stage = self.trace.stage(Op::Cleanup);
            self.lanes.cleanup();
            if let Some(stage) = stage {
                stage.finish(End::Success);
            }
        }
        // A listener can resume a hold as soon as it receives RunFinished.
        // Finish both persistence and cleanup before releasing the lease.
        lease
            .unlock()
            .map_err(|_| "Cannot release workflow lease")?;
        // RunFinished ends a UI segment. The journal can still be resumed:
        // leave the logical root open and report the segment's outcome now.
        if matches!(phase, Phase::Held | Phase::Paused | Phase::Interrupted)
            || (phase == Phase::Failed && self.session.retry_point().is_some())
        {
            self.trace.suspend(outcome);
        } else {
            self.trace.terminal(outcome, self.host.elapsed_ms);
        }
        let _ = self.live.send(end);
        Ok(())
    }
}
