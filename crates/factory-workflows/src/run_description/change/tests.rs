use super::*;
use crate::{
    RunStepDetail, RunStepStatus, ToolStatusTone,
    changes::{Changes, File, Line, Update},
    run_facts::{Moment, RunFact, Timing},
    transcript::{EntryId, EntryRecord},
};

fn record(view: &mut View, id: &str, path: &str, kind: &str, description: Option<&str>) {
    let row = view.steps.len();
    view.steps.push(RunStepDetail {
        title: path.into(),
        node_path: path.parse().unwrap(),
        step_kind: kind.into(),
        status: RunStepStatus::Done,
        ..Default::default()
    });
    for change in [
        Timing::Start {
            lanes: vec![],
            configured_agent: Some("Reviewer".into()),
        },
        Timing::End {
            status: RunStepStatus::Done,
            duration_ms: Some(100),
        },
    ] {
        view.facts.apply(
            &view.steps,
            &RunFact::TimingV1 {
                attempt: id.into(),
                row,
                at: Moment {
                    segment: 1,
                    tick_ms: 100,
                    unix_ms: 100,
                },
                change,
            },
        );
    }
    view.facts.tries.last_mut().unwrap().final_message = description.map(String::from);
}
fn file(path: &str, version: &str) -> File {
    File {
        path: path.into(),
        version: version.into(),
        renamed_from: None,
        before_mode: None,
        mode: Some("100644".into()),
        binary: false,
        additions: 1,
        deletions: 0,
        content: Some(version.into()),
    }
}
fn update(files: Vec<File>, writers: &[&str]) -> Update {
    Update {
        lane: None,
        key: "snapshot".into(),
        coverage: Coverage::Complete,
        writers: writers.iter().copied().map(String::from).collect(),
        patches: files
            .iter()
            .map(|f| {
                (
                    f.version.clone(),
                    std::sync::Arc::new(vec![Line {
                        old: None,
                        new: Some(1),
                        text: "added".into(),
                    }]),
                )
            })
            .collect(),
        files,
        gate: None,
        merged: vec![],
        attempts: Default::default(),
    }
}
fn read(v: &View, s: &Changes) -> Change {
    Description::from_view(v).change(v, s.latest.as_ref().unwrap())
}

#[test]
fn last_writers_only_once_and_in_first_visit_order_even_after_a_rename_and_an_ambiguous_edit() {
    let mut v = View::default();
    record(
        &mut v,
        "a",
        "lane/author",
        "agent_task",
        Some("prior summary"),
    );
    record(
        &mut v,
        "b",
        "lane/test",
        "shell_command",
        Some("never use for shell"),
    );
    record(
        &mut v,
        "c",
        "lane/author",
        "agent_task",
        Some("Tested. Fixed the total. Wrote notes."),
    );
    let entry = EntryId::new_v4();
    let mut meta = EntryRecord::new(entry);
    meta.attempt = "b".into();
    v.steps[1].transcript.push(Entry::ToolCall {
        record: Some(Box::new(meta)),
        verb: "Ran".into(),
        target: "cargo test".into(),
        status_text: "done".into(),
        status_tone: ToolStatusTone::Success,
        output_lines: vec![],
        expanded: false,
    });
    let s = &mut v.facts.changes;
    s.apply(&update(vec![], &[]));
    s.apply(&update(
        vec![
            file("gone", "0"),
            file("old", "a1"),
            file("ambiguous", "a2"),
        ],
        &["a"],
    ));
    let mut renamed = file("new", "b");
    renamed.renamed_from = Some("old".into());
    let mut files = vec![renamed, file("ambiguous", "a2")];
    s.apply(&update(files.clone(), &["b"]));
    files.extend([file("later", "c1"), file("report", "c2")]);
    s.apply(&update(files.clone(), &["c"]));
    files[1] = file("ambiguous", "d");
    s.apply(&update(files, &["b", "c"]));
    let change = read(&v, &v.facts.changes);
    assert_eq!(
        (change.files, change.additions, change.deletions),
        (4, 4, 0)
    );
    assert!(!change.incomplete);
    let [first, second, other] = &change.parts[..] else {
        panic!("{change:?}")
    };
    assert_eq!(first.title, "lane/author");
    assert_eq!(first.files.len(), 2);
    let voice = first.description.as_ref().unwrap();
    assert_eq!(voice.agent, "Reviewer");
    assert_eq!(voice.message, "Tested. Fixed the total. Wrote notes.");
    assert!(second.description.is_none());
    assert_eq!(
        second.commands,
        [(EntryKey::Recorded(entry), "cargo test".into())]
    );
    assert_eq!(second.files[0].recorded.file.path, "new");
    assert_eq!(second.files[0].earlier, ["lane/author"]);
    assert_eq!(other.title, "Other changes");
    assert_eq!(other.files[0].possible, ["lane/author", "lane/test"]);
    assert!(other.commands.is_empty());
    v.facts.tries.last_mut().unwrap().final_message = None;
    assert!(read(&v, &v.facts.changes).parts[0].description.is_none());
}

#[test]
fn kept_lanes_contribute_once_and_the_original_review_survives_the_merge() {
    let mut v = View::default();
    record(
        &mut v,
        "a",
        "lane/author",
        "agent_task",
        Some("Created a file."),
    );
    let s = &mut v.facts.changes;
    s.apply(&update(vec![], &[]));
    let lane: NodePath = "work/a".parse().unwrap();
    let mut empty = update(vec![], &[]);
    empty.lane = Some(lane.clone());
    s.apply(&empty);
    let mut copy = update(vec![file("a", "a")], &["a"]);
    copy.lane = Some(lane.clone());
    copy.gate = Some("gate".into());
    s.apply(&copy);
    assert_eq!(s.lanes.len(), 1);
    let mut merged = update(vec![file("a", "a")], &[]);
    merged.merged = vec![lane];
    s.apply(&merged);
    assert!(s.lanes.is_empty());
    assert_eq!(s.gates["gate"].files.len(), 1);
    assert_eq!(read(&v, &v.facts.changes).parts[0].title, "lane/author");
    v.facts.changes.apply(&update(vec![], &["a"]));
    assert!(read(&v, &v.facts.changes).parts.is_empty());
    assert_eq!(v.facts.changes.gates["gate"].files.len(), 1);
}

#[test]
fn seen_depends_on_the_original_step_files_modes_and_attribution() {
    use BookmarkStatus::*;
    let mut v = View::default();
    record(&mut v, "a", "one/step", "agent_task", None);
    let s = &mut v.facts.changes;
    s.apply(&update(vec![], &[]));
    s.apply(&update(vec![file("a.rs", "a"), file("b.rs", "b")], &["a"]));
    let mut p = read(&v, &v.facts.changes).parts.remove(0);
    let saved = [p.bookmark(None, None)];
    let status = |p: &Part| p.bookmark(None, None).status(&saved);
    p.files.reverse();
    p.title = "Renamed title".into();
    assert_eq!(status(&p), Seen);
    assert_eq!(p.bookmark(Some("gate"), None).status(&saved), Unseen);
    assert_eq!(
        p.bookmark(None, Some(&"lane".parse().unwrap()))
            .status(&saved),
        Unseen
    );
    for change in 0..9 {
        let mut other = p.clone();
        let first = &mut other.files[0].recorded;
        match change {
            0 => first.file.mode = Some("100755".into()),
            1 => first.file.path = "c.rs".into(),
            2 => first.file.renamed_from = Some("old.rs".into()),
            3 => first.file.content = Some("new".into()),
            4 => first.file.version = "new".into(),
            5 => first.last.push("another".into()),
            6 => first.contributors.push("b".into()),
            7 => {
                other.files.pop();
            }
            _ => other.path = Some("two/step".parse().unwrap()),
        }
        assert_eq!(status(&other), Changed, "{change}");
    }
    let version = p.bookmark(Some("gate"), None);
    let saved = [version.clone()];
    assert_eq!(version.status(&saved), Seen);
    assert_eq!(p.bookmark(Some("second"), None).status(&saved), Unseen);
}
