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
        assert!(db.output.waiting["one"].bytes <= MAX_PENDING);
        assert_eq!(db.output.waiting["one"].reason, Some(Failure::Lost));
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
