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
fn delayed_redaction_keeps_observed_order_across_streams_and_pages() {
    use Stream::{Stderr, Stdout};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    let entry = EntryId::new_v4();
    let db = Arc::new(Mutex::new(db));
    let sink = Results::new(db.clone(), project);
    let mut w = writer(entry, move |chunk| {
        sink.write("one", chunk.clone()).unwrap();
        sink.write("one", chunk).unwrap();
    });
    // Waiting for the end of a secret on one pipe must not force
    // unbounded buffering on another, or reorder the reader's copy.
    w.push(Stderr, "one ");
    w.push(Stdout, "two SPLIT_");
    let long = "長".repeat(CHUNK_BYTES * 2);
    w.push(Stderr, &long);
    w.flush();
    let first = db.lock().unwrap().tool_output(project, "one", entry, None);
    assert_eq!(first.state, State::Incomplete);
    assert!(first.next.is_some());
    w.push(Stdout, "SECRET three\r\n");
    w.push(Stderr, "four\n");
    w.push(Stdout, "five");
    w.push(Stderr, "six");
    let seal = w.finish(true);
    confirm(&db.lock().unwrap(), project, "one", seal);
    drop(db);

    let db = ProjectDatabase::open(&path).unwrap();
    let read = |db: &ProjectDatabase| {
        let mut all = Vec::<(Stream, String)>::new();
        let mut cursor = None;
        let mut seq = 0;
        loop {
            let page = db.tool_output(project, "one", entry, cursor);
            assert_eq!(page.state, State::Complete);
            for part in page.parts {
                seq += 1;
                assert_eq!(part.sequence, seq);
                if let Some((last, text)) = all.last_mut()
                    && *last == part.stream
                {
                    text.push_str(&part.text);
                } else {
                    all.push((part.stream, part.text));
                }
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        all
    };
    let mut expected = vec![
        (Stderr, "one ".to_owned()),
        (Stdout, "two [secret:TOKEN]".into()),
        (Stderr, long),
        (Stdout, " three\r\n".into()),
        (Stderr, "four\n".into()),
        (Stdout, "five".into()),
        (Stderr, "six".into()),
    ];
    let before = read(&db);
    assert!(
        before == expected,
        "observed groups {:?}",
        before.iter().map(|(s, t)| (s, t.len())).collect::<Vec<_>>()
    );
    let redactor = SecretRedactor::from_raw_pairs([("NEW".into(), "three".into())]);
    db.scrub_persisted_transcripts(&redactor).unwrap();
    expected[3].1 = " [secret:NEW]\r\n".into();
    assert!(read(&db) == expected);
}

#[test]
fn reopen_twenty_megabytes_in_ranges_without_growing_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    db.keep_tool_output().unwrap();
    db.keep_output_order().unwrap();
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

#[test]
fn output_preview_rechecks_eligibility_size_and_busy_readers_before_removal() {
    let db = ProjectDatabase::open_in_memory().unwrap();
    let project = setup(&db);
    let (first, _) = capture(
        &db,
        project,
        "one",
        Stream::Result,
        &"x".repeat(CHUNK_BYTES * 5),
    );
    let cursor = db.tool_output(project, "one", first, None).next.unwrap();
    let (active, _) = capture(&db, project, "two", Stream::Edits, "protected");
    let bytes = 5 * CHUNK_BYTES as u64;
    status(&db, "one", Run::Failed, 5);
    let usage = db.tool_output_usage().unwrap();
    assert_eq!(usage.bytes, bytes + 9);
    assert_eq!(usage.savings(), bytes);
    assert_eq!(usage.affected.len(), 1);
    status(&db, "one", Run::Paused, 5);
    assert!(db.clean_tool_output(8, &usage).is_err());
    status(&db, "one", Run::Failed, 5);
    let reader = db.existing_output_dir().unwrap().unwrap();
    reader.lock_for_access().unwrap();
    assert!(db.clean_tool_output(8, &usage).is_err());
    drop(reader);
    assert_eq!(
        db.tool_output(project, "one", first, Some(cursor)).state,
        State::Complete
    );
    let name: String = db
        .conn
        .query_row(
            "SELECT file_key FROM tool_outputs WHERE run_id='one'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let dir = db.existing_output_dir().unwrap().unwrap();
    dir.result_file(&name, true, false)
        .unwrap()
        .set_len(bytes + 2)
        .unwrap();
    assert!(db.clean_tool_output(8, &usage).is_err());
    let next = db.tool_output_usage().unwrap();
    assert_eq!(db.clean_tool_output(10, &next).unwrap(), bytes + 2);
    assert_eq!(
        db.tool_output(project, "one", first, Some(cursor)).state,
        State::Removed { at: 10 }
    );
    assert_eq!(
        db.tool_output(project, "two", active, None).state,
        State::Complete
    );
    assert_eq!(db.tool_output_usage().unwrap().bytes, 9);
}

#[test]
fn full_sqlite_disk_reclaims_the_largest_approved_file_first_then_accepts_pending_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    let (one, _) = capture(&db, project, "one", Stream::Edits, &"x".repeat(700_000));
    let (two, _) = capture(&db, project, "one", Stream::Result, "small");
    status(&db, "one", Run::Succeeded, 10);
    let db = Arc::new(Mutex::new(db));
    let sink = Arc::new(Results::new(db.clone(), project));
    {
        // Force SQLITE_FULL when a second receipt would precede reclaiming
        // the first file. Never fill the machine's actual file system.
        let db = db.lock().unwrap();
        db.conn.execute_batch("CREATE TABLE fill_disk (payload BLOB);
            CREATE TRIGGER full_tx BEFORE UPDATE OF removed_at ON tool_outputs
              WHEN EXISTS (SELECT 1 FROM tool_outputs o JOIN tool_chunks c USING(run_id,entry) WHERE o.removed_at IS NOT NULL)
              BEGIN INSERT INTO fill_disk VALUES(zeroblob(5000000)); END;
            CREATE TRIGGER full_call BEFORE INSERT ON tool_chunks WHEN NEW.run_id='two'
              BEGIN INSERT INTO fill_disk VALUES(zeroblob(5000000)); END;").unwrap();
        let pages: i64 = db
            .conn
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        db.conn
            .pragma_update(None, "max_page_count", pages + 10)
            .unwrap();
    }
    let paused = EntryId::new_v4();
    let writer_sink = sink.clone();
    let mut w = writer(paused, move |part| {
        assert_eq!(writer_sink.write("two", part), Err(Failure::DiskFull))
    });
    w.push(Stream::Stdout, "pending");
    let seal = w.finish(true);
    {
        let db = db.lock().unwrap();
        confirm(&db, project, "two", seal);
        let usage = db.tool_output_usage().unwrap();
        assert_eq!(usage.savings(), 700005);
        assert_eq!(db.clean_tool_output(12, &usage).unwrap(), 700005);
        assert!(!db.output.has_reserve.get());
        for id in [one, two] {
            assert_eq!(
                db.tool_output(project, "one", id, None).state,
                State::Removed { at: 12 }
            );
        }
        db.conn.execute_batch("DROP TRIGGER full_call").unwrap();
    }
    sink.retry("two").unwrap();
    let page = db.lock().unwrap().tool_output(project, "two", paused, None);
    assert_eq!(page.state, State::Complete);
    assert_eq!(page.parts[0].text, "pending");
}

#[test]
#[cfg(unix)]
fn a_failed_unlink_is_durable_and_never_touches_a_link_target() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bruk.db");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = setup(&db);
    let (entry, _) = capture(&db, project, "one", Stream::Edits, "removed");
    status(&db, "one", Run::Stopped, 5);
    let key: String = db
        .conn
        .query_row(
            "SELECT file_key FROM tool_outputs WHERE run_id='one'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let file = tmp.path().join("tool-output").join(key);
    let parked = tmp.path().join("parked");
    db.in_transaction(|| db.retire_output("one", 8, None))
        .unwrap();
    std::fs::rename(&file, &parked).unwrap();
    let unrelated = tmp.path().join("private");
    std::fs::write(&unrelated, "untouched").unwrap();
    std::os::unix::fs::symlink(&unrelated, &file).unwrap();
    assert!(db.reconcile_output().is_err());
    assert_eq!(std::fs::read_to_string(&unrelated).unwrap(), "untouched");
    assert_eq!(
        db.tool_output(project, "one", entry, None).state,
        State::Removed { at: 8 }
    );
    drop(db);
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&parked, &file).unwrap();
    let db = ProjectDatabase::open(&path).unwrap();
    assert!(!file.exists());
    assert_eq!(db.tool_output_usage().unwrap().bytes, 0);
}
