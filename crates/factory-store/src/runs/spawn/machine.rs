//! Reconstruct live dependencies around a frozen definition. The journal
//! revision is checked again by the database when dispatch is claimed.
use super::*;
use factory_runner_api::Launch;
use factory_workflow_runtime::journal::{Journal, Phase};
use factory_workflows::registry::Registry;

pub(crate) fn recovery_request(
    project_name: &str,
    number: u32,
    journal: &Journal,
) -> Result<(WorkflowRunRequest, Registry), String> {
    journal.verify()?;
    let host = journal.checkpoint().host();
    let frozen = journal.checkpoint().frozen();
    let registry = crate::host::chart_registry(&crate::host::module_host_slot())?;
    frozen.registry(&registry)?;
    let workflow = WorkflowDef::from_frozen(frozen)?;
    let mut start = RunStart::again(
        host.inputs.clone(),
        host.work_key.clone(),
        host.pull_request.clone(),
        host.issue_key.clone(),
        &host.task,
    );
    start.checkout_retry = host.checkout_retry;
    start.input_keys = host.input_keys.clone();
    let mut request = core()
        .with_untracked(|core| {
            project_settings().with_untracked(|state| {
                secrets().with_untracked(|secrets| {
                    let project = core
                        .factory
                        .projects()
                        .iter()
                        .find(|p| p.name == project_name)?;
                    let catalog = crate::host::load_catalog(&project.root_path);
                    Some(run_request(
                        core,
                        state,
                        secrets,
                        project,
                        catalog,
                        workflow,
                        &start,
                        journal.run_id().into(),
                        number,
                    ))
                })
            })
        })
        .ok_or("The original project is unavailable")??;
    restore_accounts(&mut request, host);
    request.resume =
        (!host.working_dir.as_os_str().is_empty()).then(|| factory_runner_api::resume_info(host));
    Ok((request, registry))
}

pub(crate) fn resume_recovered(
    project_name: &str,
    number: u32,
    journal: Journal,
) -> Result<(), String> {
    if crate::pause::blocked() {
        return Err(crate::pause::BLOCKED.into());
    }
    if journal.phase() != Phase::Running || !journal.issued().is_empty() {
        return Err("Resolve all uncertain operations before continuing".into());
    }
    let (request, _) = recovery_request(project_name, number, &journal)?;
    let db = core()
        .with_untracked(|c| c.db.clone())
        .ok_or("Run storage is unavailable")?;
    let id = journal.run_id();
    let (saved, events) = {
        let db = db.lock().map_err(|e| e.to_string())?;
        let saved = db
            .get_workflow_run_by_id(id)
            .map_err(|e| e.to_string())?
            .ok_or("Missing run")?;
        if saved.project_id != request.project_id || saved.run_number != number {
            return Err("Run does not belong to this project".into());
        }
        let events = db
            .list_run_events(id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|e| RunnerEvent::from_history_json(&e.event_json).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        (saved, events)
    };
    let mut view = factory_runner_api::run_view_from_history(
        project_name,
        &saved.workflow_name,
        number,
        &events,
    );
    prepare_recovered_view(&mut view);
    let host = journal.checkpoint().host();
    view.accounts.clone_from(&host.accounts);
    let from_queue = queues().with_untracked(|queues| {
        saved
            .work_key
            .as_ref()
            .and_then(|key| queues.work_queues.get(project_name)?.work_item(key))
            .is_some_and(|item| item.run_number == Some(number))
    });
    let launch = RunLaunch {
        trigger: None,
        requester: None,
        input_keys: host.input_keys.clone(),
        request,
        from_queue,
        task: host.task.clone(),
        started_at: saved.started_at,
        db: Some(db),
        view: Some(view),
    };
    let config = prepare(&launch, Some(journal))?;
    start_machine(launch, true, config, None);
    Ok(())
}

/// The old worker's requests survive in history. The new worker must verify
/// each gate before it can accept an answer. Keep the gate ID, snapshot and
/// draft together, and let ApprovalRequested restore the live prompt.
fn prepare_recovered_view(view: &mut WorkflowRunViewData) {
    for step in &mut view.steps {
        if step.status == RunStepStatus::NeedsApproval {
            if let Some(id) = &step.gate_id {
                view.facts.route.requests.remove(id);
            }
            step.status = RunStepStatus::Queued;
            step.next_callout = None;
        }
    }
    // A crash can leave the last recorded state at the prompt itself.
    if let Ok(recovered) = view
        .execution_state
        .after(RunStatusEvent::Interrupted)
        .and_then(|state| state.after(RunStatusEvent::Recovered))
    {
        view.execution_state = recovered;
    }
}

pub(super) fn prepare(launch: &RunLaunch, saved: Option<Journal>) -> Result<Launch, String> {
    let req = &launch.request;
    let db = launch.db.clone().ok_or("Run storage is unavailable")?;
    let registry = crate::host::chart_registry(&crate::host::module_host_slot())?;
    let mut store = factory_storage::JournalStore::new(db, req.project_id);
    let frozen = if let Some(journal) = &saved {
        journal.verify()?;
        if journal.run_id() != req.run_id || !journal.issued().is_empty() {
            return Err("This run requires manual recovery".into());
        }
        let point = journal.checkpoint();
        point.restore(&registry)?;
        req.validate_workspace(point.host())?;
        point.frozen().clone()
    } else {
        let slot = crate::host::module_host_slot();
        let catalog = factory_workflows::catalog::Catalog::load(
            Some(&req.project_root),
            &factory_workflows::catalog::builtins(),
            &crate::host::module_definitions_in(&slot),
            registry.clone(),
        );
        let frozen = catalog.freeze(&req.workflow.canonical_id())?;
        if let Some((source, actor)) = &launch.trigger {
            store = store.with_trigger(actor.clone(), source);
        }
        if let Some(requester) = &launch.requester {
            store = store.with_requester(requester.clone());
        }
        store = store.with_initial(PersistedWorkflowRun {
            id: req.run_id.clone(),
            project_id: req.project_id,
            project_name: req.project_name.clone(),
            workflow_id: req.workflow.id.clone(),
            workflow_name: req.workflow.name.clone(),
            run_number: req.run_number,
            status: RunExecutionState::Running,
            provider: req.default_provider.label(),
            work_key: req.work_key.clone(),
            branch_name: String::new(),
            total_tokens: 0,
            total_cost_micros: 0,
            duration_ms: 0,
            summary: String::new(),
            view: WorkflowRunViewData {
                accounts: req.access.snapshot(),
                ..WorkflowRunViewData::starting(
                    &req.project_name,
                    &req.workflow.name,
                    req.run_number,
                )
            },
            started_at: launch.started_at,
            finished_at: None,
        });
        frozen
    };
    Ok(Launch {
        frozen,
        registry,
        journal: saved,
        store: Arc::new(store),
        task: launch.task.clone(),
        input_keys: launch.input_keys.clone(),
    })
}

#[test]
fn a_replayed_gate_only_asks_for_an_answer_when_the_worker_reopens_it() {
    use factory_runner_api::apply_runner_event_to_view_data;
    use factory_workflows::{RunStepDetail, run_description::Description};

    let mut view = WorkflowRunViewData::starting("checkout", "Approve", 1);
    let gate = RunnerEvent::ApprovalRequested {
        gate_id: "second".into(),
        step_index: 1,
        step_title: "Review".into(),
        node_path: "review/gate".parse().unwrap(),
        prompt: "Second approval".into(),
        branch_name: "main".into(),
        base_branch: "main".into(),
        diff_summary: vec![],
        choices: vec![],
    };
    view.steps = vec![
        RunStepDetail {
            status: RunStepStatus::Done,
            gate_id: Some("first".into()),
            ..Default::default()
        },
        RunStepDetail {
            node_path: "review/gate".parse().unwrap(),
            ..Default::default()
        },
    ];
    apply_runner_event_to_view_data(&mut view, &gate);
    view.facts
        .route
        .requests
        .insert("second".into(), view.steps[1].node_path.clone());
    assert_eq!(view.execution_state, RunExecutionState::NeedsApproval);

    let mut interrupted = view.clone();
    interrupted
        .change_status(RunStatusEvent::Interrupted)
        .unwrap();
    prepare_recovered_view(&mut interrupted);
    prepare_recovered_view(&mut view);
    assert_eq!(view, interrupted);
    let (headline, _) = Description::overview(&view);
    assert!(headline.requests.is_empty());
    assert_eq!(view.execution_state, RunExecutionState::Running);
    assert_eq!(view.steps[0].status, RunStepStatus::Done);
    assert_eq!(view.steps[1].gate_id.as_deref(), Some("second"));
    assert!(view.steps[1].next_callout.is_none());

    apply_runner_event_to_view_data(&mut view, &gate);
    let (headline, _) = Description::overview(&view);
    assert_eq!(headline.requests.len(), 1);
    assert_eq!(headline.requests[0].id.as_deref(), Some("second"));
    assert_eq!(view.execution_state, RunExecutionState::NeedsApproval);
}
