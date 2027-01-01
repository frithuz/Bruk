use super::*;
use factory_workflows::output::Failure;
#[path = "../support/output.rs"]
mod output;
use factory_runner::chart::{self, Launch};
use factory_storage::{JournalStore, PersistedWorkflowRun, ProjectDatabase};
use factory_workflows::{
    WorkflowRunViewData,
    output::{State, Stream},
};

pub(super) struct Saved {
    _home: tempfile::TempDir,
    db: ProjectDatabase,
    run: String,
}

impl Saved {
    fn read(&self, entry: &StepTranscriptEntry, state: State, stream: Stream) -> String {
        let mut cursor = None;
        let mut text = String::new();
        loop {
            let page = self
                .db
                .tool_output(1, &self.run, entry.id().unwrap(), cursor);
            assert_eq!(page.state, state);
            for part in page.parts {
                assert!(!part.text.contains("PRIVATE_CANARY"));
                if part.stream == stream {
                    text.push_str(&part.text);
                }
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        text
    }

    pub(super) fn check(&self, entry: &StepTranscriptEntry, state: State, expected: &str) {
        assert_eq!(self.read(entry, state, Stream::Result), expected);
    }
}

pub(super) fn profile(
    req: WorkflowRunRequest,
    observe: impl FnMut(&RunControlHandle, &RunnerEvent),
) -> (Vec<RunnerEvent>, Saved) {
    exercise(req, observe, None)
}

fn exercise(
    mut req: WorkflowRunRequest,
    observe: impl FnMut(&RunControlHandle, &RunnerEvent),
    inject: Option<(Stream, char, Option<Failure>)>,
) -> (Vec<RunnerEvent>, Saved) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("profile.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("repo", req.project_root.to_str().unwrap(), "main", "")
        .unwrap();
    req.project_id = project.id;
    let run = req.run_id.clone();
    let saved = PersistedWorkflowRun {
        id: run.clone(),
        project_id: project.id,
        project_name: "repo".into(),
        workflow_id: req.workflow.canonical_id(),
        workflow_name: req.workflow.name.clone(),
        run_number: 1,
        status: RunExecutionState::Running,
        provider: "agent".into(),
        work_key: req.work_key.clone(),
        branch_name: "main".into(),
        total_tokens: 0,
        total_cost_micros: 0,
        duration_ms: 0,
        summary: String::new(),
        view: WorkflowRunViewData::empty("repo", "Test"),
        started_at: 1,
        finished_at: None,
    };
    let journal = JournalStore::new(Arc::new(Mutex::new(db)), project.id).with_initial(saved);
    let fault = inject.map(|(stream, starts, error)| {
        Arc::new(output::Fault {
            stream,
            folder: home.path().into(),
            starts,
            error,
            writes: Default::default(),
        })
    });
    let store: Arc<dyn factory_workflow_runtime::journal::Store> = if let Some(fault) = &fault {
        Arc::new(output::Device {
            journal,
            fault: fault.clone(),
        })
    } else {
        Arc::new(journal)
    };
    let launch = |resume| Launch {
        frozen: req.catalog.charts.freeze_document(&req.workflow).unwrap(),
        registry: req.catalog.charts.registry.clone(),
        journal: resume,
        store: store.clone(),
        task: "Test".into(),
        input_keys: vec![],
    };
    let start = Instant::now();
    let mut events = collect_events(chart::spawn(req.clone(), launch(None)), observe);
    let db = ProjectDatabase::open(&path).unwrap();
    if let Some(fault) = fault {
        assert!(fault.writes.load(Ordering::SeqCst) >= 3);
        if fault.error.is_some() {
            assert_eq!(run_status(&events).0, RunExecutionState::Paused);
            let journal = db.workflow_journal(project.id, &run).unwrap().unwrap();
            let pause = journal.checkpoint().host().storage.unwrap();
            assert_eq!(Some(pause.reason), fault.error);
            assert_eq!(
                db.tool_output(project.id, &run, pause.entry, None).state,
                State::Incomplete
            );
            let resumed =
                collect_events(chart::spawn(req.clone(), launch(Some(journal))), |_, _| {});
            assert_eq!(run_status(&resumed).0, RunExecutionState::Succeeded);
            events.extend(resumed);
        } else {
            assert!(
                start.elapsed()
                    >= Duration::from_millis(25 * fault.writes.load(Ordering::SeqCst) as u64)
            );
            assert_eq!(run_status(&events).0, RunExecutionState::Succeeded);
        }
    }
    let saved = db.list_run_events(&run).unwrap();
    let mut history = vec![];
    for row in saved {
        assert!(!row.event_json.contains("PRIVATE_CANARY"));
        history.push(RunnerEvent::from_history_json(&row.event_json).unwrap());
    }
    let replay = |events: &[RunnerEvent]| {
        factory_runner_api::run_view_from_history("repo", "Test", 1, events)
    };
    assert_eq!(replay(&history).steps, replay(&events).steps);
    (
        events,
        Saved {
            _home: home,
            db,
            run,
        },
    )
}

fn shown(events: &[RunnerEvent]) -> Vec<StepTranscriptEntry> {
    factory_runner_api::run_view_from_history("repo", "Test", 1, events)
        .steps
        .remove(0)
        .transcript
        .into_iter()
        .filter(|e| matches!(e, StepTranscriptEntry::ToolCall { .. }))
        .collect()
}

#[test]
fn deltas_late_bytes_and_replacements_are_not_inferred_from_prefixes() {
    let agent = BuiltinAgent::Codex;
    let f=fixture(agent,agent.fake().on_prompt(|turn|{
        for id in ["snapshot","append","huge","mcp","private"]{
            turn.tool_call(json!({"toolCallId":id,"title":id,"kind":"execute","status":"in_progress","_meta":{"is_mcp_tool_call":matches!(id,"mcp"|"private")}}));
        }
        let delta=|id:&str,data:&str|turn.tool_call_update(json!({"toolCallId":id,"_meta":{"terminal_output_delta":{"terminal_id":id,"data":data}}}));
        for body in ["a","ab"]{
            delta("append",body);
            turn.tool_call_update(json!({"toolCallId":"snapshot","content":[{"type":"content","content":{"type":"text","text":body}}]}));
        }
        let block="a".repeat(1024*1024);
        for _ in 0..10 {delta("huge",&block)}
        delta("huge","middle PRIVATE_");
        turn.tool_call_update(json!({"toolCallId":"huge","status":"failed"}));
        delta("huge","CANARY\n");
        for _ in 0..11{delta("huge",&block)}
        delta("huge","last line");
        turn.tool_call_update(json!({"toolCallId":"huge","_meta":{"terminal_exit":{"terminal_id":"huge","exit_code":9}}}));
        for id in ["mcp","private"]{
            turn.tool_call_update(json!({"toolCallId":id,"rawOutput":{"result":{"content":[{"type":"image","data":"hidden bytes"}]}}}));
        }
        turn.tool_call_update(json!({"toolCallId":"mcp","rawOutput":{"result":{
            "content":[{"type":"text","text":"yes PRIVATE_"},{"type":"image","data":"hidden"},{"type":"text","text":"CANARY"}],"structuredContent":{"private":"hidden"}
        },"error":"hidden"}}));
        for id in ["append","snapshot","mcp","private"]{
            turn.tool_call_update(json!({"toolCallId":id,"status":"completed"}));
        }
        turn.message("Done.");
        FakeTurnEnd::end_turn().with_usage(usage())
    }));
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    req.secret_resolver = Some(project_secret_resolver("KEY", "PRIVATE_CANARY"));
    let (events, saved) = profile(req, |_, _| {});
    assert_eq!(run_status(&events).0, RunExecutionState::Succeeded);
    let calls = shown(&events);
    assert_eq!(calls.len(), 5);
    saved.check(&calls[0], State::Complete, "ab");
    saved.check(&calls[1], State::Complete, "aab");
    assert_eq!(calls[2].record().unwrap().exit_code, Some(9));
    let result = saved.read(&calls[2], State::Complete, Stream::Result);
    assert!(
        result
            == format!(
                "{}middle [secret:KEY]\n{}last line",
                "a".repeat(10 * 1024 * 1024),
                "a".repeat(11 * 1024 * 1024)
            )
    );
    saved.check(&calls[3], State::Complete, "yes [secret:KEY]");
    saved.check(&calls[4], State::Incomplete, "");
    let transcript = format!("{calls:?}");
    assert!(transcript.len() < 16 * 1024);
    assert!(!transcript.contains("hidden"));
}

#[test]
fn stopping_tool_transfers_keeps_the_last_visible_bytes() {
    let agent = BuiltinAgent::Claude;
    let f=fixture(agent,agent.fake().on_prompt(|turn|{
        turn.tool_call(json!({"toolCallId":"partial","title":"working","kind":"read","status":"in_progress","content":[{"type":"content","content":{"type":"text","text":"received"}}]}));
        turn.wait_for_cancel(Duration::from_secs(20));
        FakeTurnEnd::cancelled().with_usage(usage())
    }));
    let (events, saved) = profile(
        f.request(ProjectSandboxMode::WorkspaceWrite),
        |control, event| {
            if matches!(event,RunnerEvent::TranscriptReplaced{entry:StepTranscriptEntry::ToolCall{output_lines,..},..} if !output_lines.is_empty())
            {
                control.stop();
            }
        },
    );
    assert_eq!(run_status(&events).0, RunExecutionState::Stopped);
    saved.check(&shown(&events)[0], State::Incomplete, "received");
}

#[test]
fn parent_and_child_wait_for_slow_storage_and_resume_after_failed_writes() {
    for (initial, failure) in [
        ('p', None),
        ('c', None),
        ('p', Some(Failure::DiskFull)),
        ('c', Some(Failure::Unavailable)),
    ] {
        let agent = BuiltinAgent::Claude;
        let dispatched = Arc::new(AtomicU32::new(0));
        let calls = dispatched.clone();
        let f=fixture(agent,agent.fake().starting_mcp_servers().on_prompt(move |turn|{
            calls.fetch_add(1,Ordering::SeqCst);
            let parent=turn.prompt_text()=="Do the work.";
            let id=if parent {"parent"}else{"child"};
            turn.tool_call(json!({"toolCallId":"same","title":id,"kind":"read","status":"in_progress"}));
            let result=hand_work_to_helper(turn);
            let body=if parent {"p"}else{"c"}.repeat(200_000);
            turn.tool_call_update(json!({"toolCallId":"same","status":"completed","content":[{"type":"content","content":{"type":"text","text":body}}]}));
            result
        }));
        let (events, saved) = exercise(
            f.request_with(ProjectSandboxMode::WorkspaceWrite, "lead"),
            |_, _| {},
            Some((Stream::Result, initial, failure)),
        );
        assert_eq!(dispatched.load(Ordering::SeqCst), 2);
        let view = factory_runner_api::run_view_from_history("repo", "Test", 1, &events);
        let step = &view.steps[0];
        for (entries, start) in [
            (&step.transcript, "p"),
            (&step.subagents().next().unwrap().entries, "c"),
        ] {
            let entry = entries
                .iter()
                .find(|e| matches!(e, StepTranscriptEntry::ToolCall { .. }))
                .unwrap();
            saved.check(entry, State::Complete, &start.repeat(200_000));
        }
    }
}

#[test]
fn multi_file_edit_reopens_with_all_hunks_even_after_storage_recovers() {
    let agent = BuiltinAgent::Claude;
    let f=fixture(agent,agent.fake().on_prompt(|turn|{
        turn.tool_call(json!({"toolCallId":"edit","title":"Update","kind":"edit","status":"in_progress",
            "content":[{"type":"diff","path":"one","oldText":"old","newText":"superseded"}]}));
        let old=(1..=50).map(|n|format!("original {n}\n")).collect::<String>().replace("original 5\n","PRIVATE_CANARY\n");
        let new=old.replace("original 4\n","top\n").replace("original 25\n","middle PRIVATE_CANARY\n")
            .replace("original 50\n","end\n");
        let mut content=vec![
            json!({"type":"diff","path":"one","oldText":old,"newText":new}),
            json!({"type":"diff","path":"large","newText":format!("{}marker{}last","z".repeat(1_300_000),"z".repeat(1_300_000))})
        ];
        for i in 0..16{
            content.push(json!({"type":"diff","path":"same","oldText":i.to_string(),"newText":(i+1).to_string()}));
        }
        turn.tool_call_update(json!({"toolCallId":"edit","status":"completed","content":content}));
        turn.tool_call(json!({"toolCallId":"missing","title":"Edit","kind":"edit","status":"completed","locations":[{"path":"missing.txt"}]}));
        turn.message("Done.");
        FakeTurnEnd::end_turn().with_usage(usage())
    }));
    let mut req = f.request(ProjectSandboxMode::WorkspaceWrite);
    req.secret_resolver = Some(project_secret_resolver("KEY", "PRIVATE_CANARY"));
    let (events, saved) = exercise(
        req,
        |_, _| {},
        Some((Stream::Edits, 'z', Some(Failure::DiskFull))),
    );
    fs::write(f.repo.join("one"), "later change").unwrap();
    let calls = shown(&events);
    let patch = saved.read(&calls[0], State::Complete, Stream::Edits);
    assert!(!patch.contains("later change") && !patch.contains("superseded"));
    assert!(patch.contains("@@ -1,7 +1,7 @@"));
    assert!(patch.contains(" [secret:KEY]\n"));
    assert!(patch.contains("@@ -22,7 +22,7 @@"));
    assert!(patch.contains("+middle [secret:KEY]\n"));
    assert!(patch.contains("@@ -47,4 +47,4 @@"));
    assert_eq!(patch.matches("Edit  same\n").count(), 16);
    assert!(patch.contains(&format!(
        "+{}marker{}last\n",
        "z".repeat(1_300_000),
        "z".repeat(1_300_000)
    )));
    let StepTranscriptEntry::ToolCall { output_lines, .. } = &calls[0] else {
        panic!()
    };
    assert_eq!(output_lines.len(), 11);
    assert_eq!(output_lines[0].muted_suffix.as_deref(), Some("+3 −3"));
    assert!(output_lines.last().unwrap().text.contains("8 more edits"));
    let missing = saved.read(&calls[1], State::Complete, Stream::Edits);
    assert!(
        missing.contains("missing.txt") && missing.contains("Bruk didn’t receive the edited lines")
    );
    let db = &saved.db;
    let mut record = db.get_workflow_run_by_id(&saved.run).unwrap().unwrap();
    record.status = RunExecutionState::Succeeded;
    record.finished_at = Some(2);
    record.view = factory_runner_api::run_view_from_history("repo", "Test", 1, &events);
    db.save_workflow_run(&record).unwrap();
    assert_eq!(db.sweep_tool_output(2 + 30 * 86400).unwrap(), 2);
    assert_eq!(
        db.tool_output(1, &saved.run, calls[0].id().unwrap(), None)
            .state,
        State::Expired { days: 30 }
    );
    assert_eq!(
        db.get_workflow_run_by_id(&saved.run).unwrap().unwrap().view,
        record.view
    );
}
