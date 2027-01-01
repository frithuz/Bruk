use super::*;
use factory_secrets::SecretRedactor;
use factory_workflows::{output::Writer, run_facts::RunFact};

fn setup(db: &ProjectDatabase) -> ProjectId {
    let project = db
        .register_project("project", "/work/app", "main", "")
        .unwrap();
    for name in ["one", "two"] {
        let mut saved = super::super::tests::run_record(name, &project);
        saved.status = factory_workflows::RunExecutionState::Running;
        saved.finished_at = None;
        db.save_workflow_run(&saved).unwrap();
    }
    project.id
}

fn writer(entry: EntryId, f: impl Fn(Chunk) + Send + Sync + 'static) -> Writer {
    let secrets = SecretRedactor::from_raw_pairs([("TOKEN".into(), "SPLIT_SECRET".into())]);
    Writer::new(entry, Arc::new(secrets), f)
}

fn confirm(db: &ProjectDatabase, project: ProjectId, run: &str, seal: Seal) {
    let event = serde_json::json!({"kind":"recorded","fact":RunFact::OutputV1{seal}}).to_string();
    db.confirm_output(run, project, &[event]).unwrap();
}

#[test]
fn reopen_twenty_megabytes_in_ranges_without_growing_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    db.keep_tool_output().unwrap();
    let original = db.get_workflow_run_by_id("one").unwrap().unwrap();
    let entry = EntryId::new_v4();
    let db = Arc::new(Mutex::new(db));
    let sink = Results::new(db.clone(), project);
    let mut w = writer(entry, move |chunk| {
        assert!(chunk.text().len() <= CHUNK_BYTES);
        sink.write("one", chunk.clone()).unwrap();
        sink.write("one", chunk).unwrap();
    });
    let block = "北".repeat(350_000);
    w.push(Stream::Stdout, "first\r\n\n");
    for n in 0..20 {
        if n == 10 {
            w.push(Stream::Stdout, "middle SPLIT_");
            w.flush();
            w.push(Stream::Stdout, "SECRET end");
        }
        w.push(Stream::Stdout, &block);
    }
    w.push(Stream::Stdout, "last");
    let lines = (0..5000).map(|n| format!("line {n}\n")).collect::<String>();
    w.push(Stream::Stderr, &lines);
    let seal = w.finish(true);
    {
        let db = db.lock().unwrap();
        let page = db.tool_output(project, "one", entry, None);
        assert_eq!(page.state, State::Incomplete);
        assert_eq!(page.parts.len(), PAGE_PARTS);
        assert!(page.next.is_some());
        confirm(&db, project, "one", seal);
        assert_eq!(db.get_workflow_run_by_id("one").unwrap().unwrap(), original);
    }
    drop(db);
    let db = ProjectDatabase::open(&path).unwrap();
    let mut cursor = None;
    let mut streams: BTreeMap<Stream, String> = BTreeMap::new();
    let mut seq = 0;
    loop {
        let page = db.tool_output(project, "one", entry, cursor);
        assert_eq!(page.state, State::Complete);
        for part in page.parts {
            assert_eq!(part.sequence, seq + 1);
            seq += 1;
            streams.entry(part.stream).or_default().push_str(&part.text);
        }
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seq, seal.count);
    let expected = format!(
        "first\r\n\n{}middle [secret:TOKEN] end{}last",
        block.repeat(10),
        block.repeat(10)
    );
    assert!(streams[&Stream::Stdout] == expected);
    assert_eq!(streams[&Stream::Stderr], lines);
    let file = std::fs::read_dir(dir.path().join("tool-output"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let payload = std::fs::read_to_string(&file).unwrap();
    assert!(!payload.contains("SPLIT_"));
    let mut handle = std::fs::File::options().write(true).open(file).unwrap();
    handle.seek(SeekFrom::Start(10_000_000)).unwrap();
    handle.write_all(b"bad").unwrap();
    // A bad later page does not get read eagerly.
    let mut page = db.tool_output(project, "one", entry, None);
    assert_eq!(page.state, State::Complete);
    while let Some(next) = page.next {
        page = db.tool_output(project, "one", entry, Some(next));
    }
    assert_eq!(page.state, State::Unreadable);
}

#[test]
fn replacement_append_empty_and_missing_are_distinct() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    let db = Arc::new(Mutex::new(db));
    for (append, expected) in [(true, "aab"), (false, "ab")] {
        let entry = EntryId::new_v4();
        let sink = Results::new(db.clone(), project);
        let mut w = writer(entry, move |chunk| sink.write("one", chunk).unwrap());
        w.replace(Stream::Result, "a");
        if append {
            w.push(Stream::Result, "ab");
        } else {
            w.replace(Stream::Result, "ab");
        }
        let seal = w.finish(true);
        let db = db.lock().unwrap();
        confirm(&db, project, "one", seal);
        let page = db.tool_output(project, "one", entry, None);
        assert_eq!(page.state, State::Complete);
        assert_eq!(
            page.parts
                .iter()
                .map(|p| p.text.as_str())
                .collect::<String>(),
            expected
        );
        assert_eq!(
            db.tool_output(project, "two", entry, None).state,
            State::Unavailable
        );
        assert_eq!(
            db.tool_output(project + 1, "one", entry, None).state,
            State::Unavailable
        );
    }
    let db = db.lock().unwrap();
    for (complete, state) in [(true, State::Empty), (false, State::Incomplete)] {
        let entry = EntryId::new_v4();
        confirm(
            &db,
            project,
            "one",
            writer(entry, |_| unreachable!()).finish(complete),
        );
        assert_eq!(db.tool_output(project, "one", entry, None).state, state);
    }
}

#[test]
fn failed_writes_are_bounded_recover_in_order_and_never_resurrect_a_run() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    db.conn
        .execute_batch(
            "CREATE TRIGGER fail_output BEFORE INSERT ON tool_chunks WHEN NEW.run_id='one'
        BEGIN SELECT RAISE(ABORT,'unavailable'); END;",
        )
        .unwrap();
    let db = Arc::new(Mutex::new(db));
    let entry = EntryId::new_v4();
    let sink = Arc::new(Results::new(db.clone(), project));
    let collect = sink.clone();
    let mut w = writer(entry, move |part| {
        assert!(collect.write("one", part).is_err());
    });
    w.push(Stream::Result, "before ");
    w.flush();
    w.push(Stream::Result, "failure");
    let seal = w.finish(true);
    assert!(sink.retry("one").is_err());
    let other = EntryId::new_v4();
    let collect = sink.clone();
    let mut w = writer(other, move |chunk| {
        collect.write("two", chunk).unwrap();
    });
    w.push(Stream::Result, "healthy");
    let healthy = w.finish(true);
    let lost = EntryId::new_v4();
    let collect = sink.clone();
    let mut w = writer(lost, move |chunk| {
        assert!(collect.write("one", chunk).is_err());
    });
    w.push(Stream::Stdout, &"x".repeat(MAX_PENDING + 1));
    let overflow = w.finish(true);
    {
        let db = db.lock().unwrap();
        assert!(db.output.waiting.borrow()["one"].bytes <= MAX_PENDING);
        assert_eq!(
            db.output.waiting.borrow()["one"].reason,
            Some(Failure::Lost)
        );
        confirm(&db, project, "one", seal);
        confirm(&db, project, "one", overflow);
        confirm(&db, project, "two", healthy);
        assert_eq!(
            db.tool_output(project, "two", other, None).state,
            State::Complete
        );
        assert_eq!(
            db.tool_output(project, "one", entry, None).state,
            State::Incomplete
        );
        db.conn.execute_batch("DROP TRIGGER fail_output").unwrap();
    }
    sink.retry("one").unwrap();
    {
        let db = db.lock().unwrap();
        let page = db.tool_output(project, "one", entry, None);
        assert_eq!(page.state, State::Complete);
        assert_eq!(
            page.parts
                .iter()
                .map(|c| c.text.as_str())
                .collect::<String>(),
            "before failure"
        );
        assert_eq!(
            db.tool_output(project, "one", lost, None).state,
            State::Incomplete
        );
        db.conn
            .execute("DELETE FROM workflow_runs WHERE id='one'", [])
            .unwrap();
    }
    let mut late = writer(entry, move |part| {
        assert_eq!(sink.write("one", part), Err(Failure::Lost))
    });
    late.push(Stream::Stdout, "late");
    late.finish(true);
    assert_eq!(
        db.lock()
            .unwrap()
            .tool_output(project, "one", entry, None)
            .state,
        State::Unavailable
    );
}

const DAY: i64 = 86_400;
use factory_workflows::RunExecutionState as Run;

fn capture(
    db: &ProjectDatabase,
    project: ProjectId,
    run: &str,
    stream: Stream,
    text: &str,
) -> (EntryId, Chunk) {
    let entry = EntryId::new_v4();
    let parts = Arc::new(Mutex::new(vec![]));
    let data = parts.clone();
    let mut w = writer(entry, move |p| data.lock().unwrap().push(p));
    w.push(stream, text);
    let seal = w.finish(true);
    let parts = parts.lock().unwrap();
    for chunk in parts.iter() {
        db.put_output(project, run, chunk, false).unwrap();
    }
    confirm(db, project, run, seal);
    (entry, parts[0].clone())
}

fn status(db: &ProjectDatabase, run: &str, state: Run, end: i64) {
    let mut record = db.get_workflow_run_by_id(run).unwrap().unwrap();
    record.status = state;
    record.finished_at = Some(end);
    db.save_workflow_run(&record).unwrap();
}

#[test]
fn an_end_time_and_a_segment_end_alone_never_make_a_run_eligible() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    let (entry, _) = capture(&db, project, "one", Stream::Edits, "saved");
    for state in [
        Run::Interrupted,
        Run::Running,
        Run::Paused,
        Run::Pausing,
        Run::Resuming,
        Run::WaitingForSetup,
        Run::NeedsApproval,
        Run::Frozen,
        Run::NeedsSignIn,
        Run::TimedOut,
        Run::SettingsChanged,
        Run::MergeConflict,
    ] {
        status(&db, "one", state, 1);
        assert_eq!(db.sweep_tool_output(99 * DAY).unwrap(), 0, "{state:?}");
    }
    db.conn
        .execute(
            "INSERT INTO workflow_journals VALUES ('one',?1,1,0,'{}')",
            [project as i64],
        )
        .unwrap();
    for state in [Run::Failed, Run::Stopped, Run::Succeeded] {
        status(&db, "one", state, 1);
        assert_eq!(db.sweep_tool_output(99 * DAY).unwrap(), 0);
    }
    db.conn
        .execute("UPDATE workflow_journals SET terminal=1", [])
        .unwrap();
    db.conn
        .execute("UPDATE workflow_runs SET hold_json='{}' WHERE id='one'", [])
        .unwrap();
    assert_eq!(db.sweep_tool_output(99 * DAY).unwrap(), 0);
    status(&db, "one", Run::Failed, 1);
    db.conn
        .execute(
            "UPDATE workflow_runs SET hold_json=?1 WHERE id='one'",
            [r#"{"resume":{"failed_step":"shell_command"}}"#],
        )
        .unwrap();
    assert_eq!(db.sweep_tool_output(30 * DAY).unwrap(), 0);
    assert_eq!(db.sweep_tool_output(30 * DAY + 1).unwrap(), 1);
    assert_eq!(
        db.tool_output(project, "one", entry, None).state,
        State::Expired { days: 30 }
    );
}

#[test]
fn receipts_preserve_the_original_period_and_invalidate_old_ranges() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    let (entry, first) = capture(
        &db,
        project,
        "one",
        Stream::Result,
        &"z".repeat(7 * CHUNK_BYTES),
    );
    let (second, _) = capture(&db, project, "two", Stream::Edits, "edit");
    let cursor = db.tool_output(project, "one", entry, None).next.unwrap();
    status(&db, "one", Run::Stopped, 1);
    status(&db, "two", Run::Succeeded, 2);
    let mut prefs = factory_config::preferences::AppPreferences::default();
    prefs.advanced.log_retention_days = 7;
    db.save_preferences(&prefs).unwrap();
    assert_eq!(db.sweep_tool_output(7 * DAY + 1).unwrap(), 1);
    assert_eq!(
        db.put_output(project, "one", &first, true),
        Err(Failure::Lost)
    );
    prefs.advanced.log_retention_days = 60;
    db.save_preferences(&prefs).unwrap();
    assert_eq!(db.sweep_tool_output(59 * DAY).unwrap(), 0);
    assert_eq!(
        db.tool_output(project, "two", second, None).state,
        State::Complete
    );
    assert_eq!(db.sweep_tool_output(61 * DAY).unwrap(), 1);
    assert_eq!(
        db.tool_output(project, "two", second, None).state,
        State::Expired { days: 60 }
    );
    assert_eq!(
        db.tool_output(project, "one", entry, Some(cursor)).state,
        State::Expired { days: 7 }
    );
}

#[test]
fn scrub_across_chunks_expands_safely_and_keeps_streams_and_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    let text = format!(
        "{}MATCH_12345 {}",
        "Z".repeat(CHUNK_BYTES - 6),
        "MATCH_12345 ".repeat(40_000)
    );
    let (entry, _) = capture(&db, project, "one", Stream::Result, &text);
    let cursor = db.tool_output(project, "one", entry, None).next.unwrap();
    let redactor = SecretRedactor::from_raw_pairs([("NEW_TOKEN".into(), "MATCH_12345".into())]);
    db.scrub_persisted_transcripts(&redactor).unwrap();
    drop(db);
    let db = ProjectDatabase::open(&path).unwrap();
    assert_eq!(
        db.tool_output(project, "one", entry, Some(cursor)).state,
        State::Unreadable
    );
    let mut next = None;
    let mut read = String::new();
    loop {
        let page = db.tool_output(project, "one", entry, next);
        assert_eq!(page.state, State::Complete);
        for part in page.parts {
            assert!(part.text.len() <= CHUNK_BYTES);
            read.push_str(&part.text);
        }
        next = page.next;
        if next.is_none() {
            break;
        }
    }
    assert!(read == redactor.redact(&text));
    assert_eq!(
        std::fs::read_dir(dir.path().join("tool-output"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn removal_recovers_after_commit_and_reset_never_follows_a_late_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bruk.db");
    let mut db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    let (entry, first) = capture(&db, project, "one", Stream::Result, "discard me");
    let (other, _) = capture(&db, project, "two", Stream::Edits, "stay");
    let files = dir.path().join("tool-output");
    std::fs::write(files.join("unrelated"), "safe").unwrap();
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 3);
    db.conn
        .execute("DELETE FROM workflow_runs WHERE id='one'", [])
        .unwrap();
    drop(db);
    db = ProjectDatabase::open(&path).unwrap();
    assert_eq!(
        db.tool_output(project, "one", entry, None).state,
        State::Unavailable
    );
    assert_eq!(
        db.put_output(project, "one", &first, true),
        Err(Failure::Lost)
    );
    assert_eq!(
        db.tool_output(project, "two", other, None).state,
        State::Complete
    );
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 2);
    db.delete_tool_output_for_reset().unwrap();
    db.close_file().unwrap();
    assert_eq!(
        db.put_output(project, "one", &first, true),
        Err(Failure::Lost)
    );
    assert_eq!(std::fs::read_dir(&files).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(files.join("unrelated")).unwrap(),
        "safe"
    );
}

#[test]
fn scrub_multiline_patches_in_the_view_and_the_replay_even_with_a_deletion_between() {
    let redactor = SecretRedactor::from_raw_pairs([("NEW".into(), "SECRET\nVALUE".into())]);
    let patches = serde_json::json!({"version":[
        {"old":1,"new":1,"text":"SECRET\n"},
        {"old":2,"new":null,"text":"old\n"},
        {"old":null,"new":2,"text":"VALUE"}
    ]});
    let mut view = serde_json::json!({"facts":{"changes":{"patches":patches}}});
    let mut event = serde_json::json!({"fact":{"update":{"patches":patches}}});
    for value in [&mut view, &mut event] {
        super::scrub::scrub_display(value, &redactor);
        let text = value.to_string();
        assert!(!text.contains("SECRET") && !text.contains("VALUE"));
        assert!(text.contains("old") && text.contains("[secret:NEW]"));
    }
}

#[test]
fn project_removal_forgets_queued_output_and_unlinks_partial_edits() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    let other = db.register_project("two", "/work/two", "main", "").unwrap();
    let mut saved = super::super::tests::run_record("safe", &other);
    saved.status = Run::Running;
    db.save_workflow_run(&saved).unwrap();
    let (entry, _) = capture(&db, other.id, "safe", Stream::Result, "unchanged");
    let (_, part) = capture(&db, project, "one", Stream::Edits, "to remove");
    db.conn
        .execute("UPDATE tool_outputs SET complete=0 WHERE run_id='one'", [])
        .unwrap();
    db.output
        .waiting
        .borrow_mut()
        .entry("one".into())
        .or_default()
        .keep(part.clone(), Failure::Unavailable);
    assert!(db.delete_project(project).unwrap());
    assert!(db.output.waiting.borrow().is_empty());
    assert_eq!(
        db.put_output(project, "one", &part, true),
        Err(Failure::Lost)
    );
    assert_eq!(
        db.tool_output(other.id, "safe", entry, None).state,
        State::Complete
    );
    assert_eq!(
        std::fs::read_dir(db.output.temp.borrow().as_ref().unwrap().path())
            .unwrap()
            .count(),
        1
    );
}
