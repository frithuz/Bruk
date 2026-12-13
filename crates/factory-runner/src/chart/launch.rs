use super::*;
use factory_workflows::{frozen::Frozen, registry::Registry};

/// Fresh launches freeze the exact chart closure. Resume obtains the
/// checkpoint from the journal, with only live bindings supplied anew.
pub struct Launch {
    pub frozen: Frozen,
    pub registry: Registry,
    pub journal: Option<Journal>,
    pub store: Arc<dyn Store>,
    pub task: String,
    pub input_keys: Vec<factory_types::WorkKey>,
}

pub fn spawn(
    request: WorkflowRunRequest,
    launch: Launch,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    let control = RunControlHandle::new();
    let worker = control.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let run_id = request.run_id.clone();
        if let Err(message) = execute(request, launch, worker.clone(), &tx) {
            // The error may contain provider, command or checkout text.
            log::error!(target:"bruk::workflow",
                "workflow.run.unavailable run_id={} reason=runner_error interrupted={}",
                run_id.escape_debug(), worker.is_interrupted());
            if !worker.is_interrupted() {
                let _ = tx.send(RunnerEvent::RunFinished {
                    workflow_started: false,
                    status: RunExecutionState::Failed,
                    total_duration_ms: 0,
                    total_tokens: 0,
                    total_cost_micros: 0,
                    cost_is_estimate: false,
                    estimated_cost_micros: 0,
                    cost_unreported: false,
                    summary: message.clone(),
                    error: Some(message),
                });
            }
        }
    });
    (control, rx)
}

pub fn resume_info(host: &HostState) -> RunResume {
    RunResume {
        working_dir: host.working_dir.clone(),
        branch_name: host.branch_name.clone(),
        is_isolated_worktree: host.is_isolated_worktree,
        diff_base_commit: host.diff_base_commit.clone(),
        diff_base_snapshot: host.diff_base_snapshot.clone(),

        next_step_index: host.next_step_index,
        total_tokens: host.usage.tokens,
        total_cost_micros: host.usage.spent_micros,
        cost_is_estimate: host.usage.cost_is_estimate,
        estimated_cost_micros: host.usage.estimated_micros,
        cost_unreported: host.usage.cost_unreported,
        elapsed_ms: host.elapsed_ms,
        held_at_step: None,
        pending_settings: host.pending_settings.first().cloned(),
        other_settings: host.pending_settings.iter().skip(1).cloned().collect(),
        gate_answers: host.gate_answers.clone(),
        lane_copies: host.lane_copies.iter().map(|c| c.dir.clone()).collect(),
        failed_step: None,
    }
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
) -> Result<(), String> {
    let lease = crate::recovery::worker_lease(&request)?;
    let Launch {
        frozen,
        registry,
        journal,
        store,
        task,
        input_keys,
    } = launch;
    let resumed = journal.is_some();
    let retried = request
        .resume
        .as_ref()
        .is_some_and(RunResume::retries_failed_step);
    let (session, mut host, mut journal) = if let Some(journal) = journal {
        journal.verify()?;
        let saved = journal.checkpoint();
        if !(matches!(journal.phase(), Phase::Held | Phase::Running) && !retried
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
        let session = if retried {
            retry::rewind(session, &registry, &mut host)?
        } else {
            session
        };
        if let Some(resume) = &request.resume {
            if !retried {
                host.gate_answers.extend(resume.gate_answers.clone());
            }
            host.pending_settings = resume
                .pending_settings
                .iter()
                .chain(&resume.other_settings)
                .cloned()
                .collect();
        }
        host.held_reason = None;
        if host
            .lane_copies
            .iter()
            .any(|c| !c.dir.is_dir() || c.dir.is_symlink())
        {
            return Err("A saved lane workspace is missing or has changed".into());
        }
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
        let session = Session::start(frozen, &registry, &request.run_id, values, 0)?;
        let host = HostState {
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
        (session, host, journal)
    };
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
    let (tx, events) = mpsc::channel();
    let root = request.runtime_root();
    fs::create_dir_all(&root).map_err(|e| format!("Cannot access the run directory: {e}"))?;
    let mut held = controls::preflight(&request, &session, &host)?;
    let mut failure = None;
    let checkout = if held.is_some() {
        request
            .resume
            .as_ref()
            .map(|r| resumed_checkout(r, root.join(RUN_DIFF_INDEX_FILE)))
            .transpose()?
            .unwrap_or_default()
    } else {
        match prepare_checkout(&request, &root, &control) {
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
    }
    for (id, answer) in &host.gate_answers {
        control.keep_gate_decision(id, GateDecision::from(answer));
    }
    let diagram = history::diagram(&session, &registry)?;
    if resumed && request.resume.is_some() {
        let first = session.execution.pending().first();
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
        let _ = tx.send(RunnerEvent::ChartStarted {
            diagram: diagram.clone(),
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
    let env = StepEnv {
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
            serde_json::from_value(saved).map_err(|e| format!("Invalid lane workspace: {e}"))?
        }
        None => ChartLanes::new(root, host.working_dir.clone()),
    };
    lanes.acknowledged_after_recovery();
    let mut d = Driver {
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
        running: BTreeMap::new(),
        started,
        start_ms,
        held,
        limit: request.parallel_steps,
    };
    d.save(Phase::Running)?;
    if d.held.is_none() && failure.is_none() {
        if let Err(e) = preflight_workflow_secrets(&mut d.env, d.session.execution.frozen()) {
            failure = Some(e.to_string())
        } else {
            if request.pull_request.is_some() && request.resume.is_none() {
                steps::emit_live_diffs(&d.env);
            }
            d.drive()?;
        }
    }
    if d.env.control.is_interrupted() {
        log::info!(target:"bruk::workflow",
            "workflow.machine.interrupted run_id={} stage=running", request.run_id.escape_debug());
        return Ok(());
    }
    d.terminal(failure, lease)
}

impl Driver<'_> {
    fn terminal(&mut self, mut error: Option<String>, lease: std::fs::File) -> Result<(), String> {
        self.flush_events()?;
        self.snapshot_lanes()?;
        let started = error.is_none() && !self.host.working_dir.as_os_str().is_empty();
        let (phase, event, summary) = if self.env.control.is_stopped()
            || self.session.execution.status() == Status::Stopped
        {
            (
                Phase::Stopped,
                RunStatusEvent::Stopped,
                format!("Stopped '{}' by operator", self.env.request.workflow.name),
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
            (
                Phase::Failed,
                RunStatusEvent::Failed,
                format!("Failed '{}': {msg}", self.env.request.workflow.name),
            )
        };
        self.flush_events()?;
        let usage = &self.host.usage;
        let reason = match phase {
            Phase::Stopped => "operator_stop",
            Phase::Held if self.host.checkout_attempts.is_some() => "checkout",
            Phase::Held => "operational_hold",
            Phase::Completed => "final_state",
            Phase::Failed if self.session.execution.status() == Status::Error => "machine_error",
            _ => "preflight_error",
        };
        let end = RunnerEvent::RunFinished {
            workflow_started: started,
            status: end_status(self.env.request, event),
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
        log::info!(target:"bruk::workflow",
            "workflow.machine.end run_id={} phase={phase:?} reason={reason} hold={:?} retryable={} revision={}",
            self.env.request.run_id.escape_debug(), self.host.held_reason,
            self.session.retry_point().is_some(), self.journal.revision());
        if phase == Phase::Completed
            || (matches!(phase, Phase::Failed | Phase::Stopped)
                && !self.env.request.keep_failed_lane_copies
                && self.session.retry_point().is_none())
        {
            self.lanes.cleanup();
        }
        // A listener can resume a hold as soon as it receives RunFinished.
        // Finish both persistence and cleanup before releasing the lease.
        lease
            .unlock()
            .map_err(|_| "Cannot release workflow lease")?;
        let _ = self.live.send(end);
        Ok(())
    }
}
