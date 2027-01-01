use super::*;
use crate::tests::git_ok;
use factory_module_api::definitions::DefinitionBundle;
use factory_workflows::{catalog::Catalog, machine::Event, registry::Registry};
use std::fs;

const FLOW: &str = r#"
id: flow
initial: workers
states:
  workers:
    type: parallel
    states:
      left:
        initial: edit
        states:
          edit: {invoke: {id: a, src: bruk.shell, input: {command: prepare}, onDone: {target: done}}}
          done: {type: final}
      right:
        initial: edit
        states:
          edit: {invoke: {id: b, src: bruk.shell, input: {command: prepare}, onDone: {target: done}}}
          done: {type: final}
    onDone: {target: merge}
  merge:
    invoke:
      id: apply
      src: bruk.merge
      input: {block: workers, lanes: [left, right]}
      onDone: {target: done}
  done: {type: final}
"#;

fn start(source: &str) -> Execution {
    let bundle = DefinitionBundle::new().with_workflow("flow", source);
    let catalog = Catalog::load(None, &bundle, &[], Registry::default());
    let frozen = catalog.freeze("flow").unwrap();
    Execution::start(frozen, &Registry::default(), "test", json!({}), 0).unwrap()
}

fn workspace() -> (tempfile::TempDir, ChartLanes) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git_ok(&repo, &["init", "--quiet", "-b", "main"]);
    git_ok(&repo, &["config", "user.email", "dev@example.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    fs::write(repo.join("source"), "original\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "init",
        ],
    );
    let host = ChartLanes::new(dir.path().join("run"), repo);
    (dir, host)
}

fn restored(host: &ChartLanes) -> ChartLanes {
    serde_json::from_slice(&serde_json::to_vec(host).unwrap()).unwrap()
}

fn edit(host: &mut ChartLanes, run: &mut Execution, common: bool) {
    let jobs: Vec<_> = run
        .pending()
        .iter()
        .map(|work| {
            let (dir, copy, shared) = host
                .begin(run.lane_stack(&work.id).unwrap(), work, false)
                .unwrap();
            assert!(copy.is_some() && !shared);
            assert_ne!(dir, host.checkout);
            assert_eq!(
                fs::read_to_string(dir.join("source")).unwrap(),
                "original\n"
            );
            let name = if common { "source" } else { &work.invoke_id };
            fs::write(dir.join(name), format!("{}\n", work.invoke_id)).unwrap();
            work.id.clone()
        })
        .collect();
    for id in jobs.into_iter().rev() {
        let mut result = json!({"exit_code":0});
        host.complete(&id, &mut result).unwrap();
        assert!(
            result["changes"]["summary"]
                .as_str()
                .unwrap()
                .contains("1 file changed")
        );
        run.apply(Event::Completed(id, result)).unwrap();
    }
    assert_eq!(
        fs::read_to_string(host.checkout.join("source")).unwrap(),
        "original\n"
    );
}

#[test]
fn merge_keeps_only_authored_lanes_and_their_settings_holds() {
    for (selection, expected) in [
        ("left, right", vec!["a", "b"]),
        ("left", vec!["a"]),
        ("right", vec!["b"]),
    ] {
        let (_dir, mut host) = workspace();
        let mut run = start(&FLOW.replace("left, right", selection));
        edit(&mut host, &mut run, false);
        let copies = host.copies();
        let mut holds = copies
            .iter()
            .map(|c| StepSettingsChange {
                also: vec![],
                step: "edit".into(),
                agent: "agent".into(),
                lane: Some(c.lane.clone()),
                dir: Some(c.dir.clone()),
                change: factory_types::AgentSettingsChange {
                    files: vec![],
                    truncated: BTreeMap::new(),
                },
            })
            .collect();
        host = restored(&host);
        let work = &run.pending()[0];
        let result = host.service(&run, work).unwrap().unwrap();
        assert_eq!(result["changes"].as_array().unwrap().len(), expected.len());
        assert_eq!(host.service(&run, work).unwrap().unwrap(), result);
        for file in ["a", "b"] {
            assert_eq!(host.checkout.join(file).exists(), expected.contains(&file));
        }
        host.merged_settings(&mut holds);
        assert_eq!(holds.len(), expected.len());
        assert!(holds.iter().all(|change| change.dir.is_none()));
        host.cleanup();
        assert!(copies.iter().all(|c| !c.dir.exists()));
    }
}

/// A checkpoint from before changes were settled ahead of the copies can have lanes that copied one.
#[test]
fn lanes_still_going_that_copied_a_settings_change_are_found_until_they_merge() {
    const SETTINGS: &str = ".claude/settings.json";
    let (_dir, mut host) = workspace();
    let mut run = start(FLOW);
    let checkout = host.checkout.clone();
    // No tree has what git ignores, so only the copies' own files count.
    fs::write(checkout.join(".git/info/exclude"), ".claude/\n").unwrap();
    let before = factory_types::AgentSettingsSnapshot::take(&checkout);
    fs::create_dir_all(checkout.join(".claude")).unwrap();
    fs::write(checkout.join(SETTINGS), "{}").unwrap();
    let change = before.changes().unwrap();
    let found = |host: &ChartLanes, dir: &Path| host.with_change(dir, &change).unwrap();
    assert!(found(&host, &checkout).is_empty());

    edit(&mut host, &mut run, false);
    host = restored(&host);
    assert_eq!(found(&host, &checkout), ["left", "right"]);
    assert!(found(&host, Path::new("/elsewhere")).is_empty());
    let left = host.copies()[0].dir.clone();
    change.undo(&left).unwrap();
    assert_eq!(found(&host, &checkout), ["right"]);
    fs::write(left.join(SETTINGS), "{}").unwrap();

    host.service(&run, &run.pending()[0]).unwrap().unwrap();
    assert!(found(&host, &checkout).is_empty());
}

/// A block that started with the change expects to find it where its lanes merge. Undoing it there
/// would leave the block unable to merge, even once every lane's copy is without it (BRUK-924).
#[test]
fn undo_is_refused_while_a_block_that_started_with_the_change_has_to_merge() {
    const SETTINGS: &str = ".claude/settings.json";
    for undo in [false, true] {
        let (_dir, mut host) = workspace();
        let mut run = start(FLOW);
        let checkout = host.checkout.clone();
        let before = factory_types::AgentSettingsSnapshot::take(&checkout);
        fs::create_dir_all(checkout.join(".claude")).unwrap();
        fs::write(checkout.join(SETTINGS), "{}").unwrap();
        let change = before.changes().unwrap();
        edit(&mut host, &mut run, false);
        host = restored(&host);
        for copy in host.copies() {
            change.undo(&copy.dir).unwrap();
        }
        let blocked = host.with_change(&checkout, &change).unwrap();
        assert_eq!(blocked, ["left", "right"]);

        if undo {
            change.undo(&checkout).unwrap();
            let error = host.service(&run, &run.pending()[0]).unwrap_err();
            assert!(error.contains("Cannot merge over changes"), "{error}");
            // Undone already, it can't end the match again.
            assert!(host.with_change(&checkout, &change).unwrap().is_empty());
        } else {
            host.service(&run, &run.pending()[0]).unwrap().unwrap();
            assert!(checkout.join("a").exists() && checkout.join("b").exists());
        }
    }
}

/// A copy that can't be looked at isn't taken for one without the change.
#[test]
fn a_copy_that_cannot_be_checked_is_an_error() {
    let (_dir, mut host) = workspace();
    let mut run = start(FLOW);
    let checkout = host.checkout.clone();
    let before = factory_types::AgentSettingsSnapshot::take(&checkout);
    fs::create_dir_all(checkout.join(".claude")).unwrap();
    fs::write(checkout.join(".claude/settings.json"), "{}").unwrap();
    let change = before.changes().unwrap();
    edit(&mut host, &mut run, false);
    let left = host.copies()[0].dir.clone();
    fs::rename(left.join(".claude"), left.join("moved")).unwrap();
    std::os::unix::fs::symlink(left.join("moved"), left.join(".claude")).unwrap();
    let error = host.with_change(&checkout, &change).unwrap_err();
    assert!(error.contains("lane 'left'"), "{error}");
}

const SETTINGS: &str = ".claude/settings.json";

/// What the two lanes of [`FLOW`] do to [`SETTINGS`], which is `start` as they begin: what someone
/// agreed to already, and then what waits. `None` is no file.
struct Lanes<'a> {
    start: Option<&'a str>,
    left: [Option<&'a str>; 2],
    right: [Option<&'a str>; 2],
}

fn put(dir: &Path, content: Option<&str>) {
    let file = dir.join(SETTINGS);
    match content {
        Some(content) => {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        None => {
            let _ = fs::remove_file(file);
        }
    }
}

fn settings(host: &ChartLanes) -> Option<String> {
    fs::read_to_string(host.checkout.join(SETTINGS)).ok()
}

impl Lanes<'_> {
    /// Runs the lanes to their merge, with the changes that wait, oldest first.
    fn run(
        &self,
    ) -> (
        tempfile::TempDir,
        ChartLanes,
        Execution,
        Vec<StepSettingsChange>,
    ) {
        let (dir, mut host) = workspace();
        put(&host.checkout, self.start);
        let mut run = start(FLOW);
        let mut waiting = vec![];
        let jobs = run.pending().to_vec();
        for (work, [agreed, last]) in jobs.iter().zip([self.left, self.right]) {
            let stack = run.lane_stack(&work.id).unwrap();
            let lane = stack[0].id.clone();
            let (copy, _, _) = host.begin(stack, work, false).unwrap();
            put(&copy, agreed);
            let before = factory_types::AgentSettingsSnapshot::take(&copy);
            put(&copy, last);
            if let Some(change) = before.changes() {
                waiting.push(StepSettingsChange {
                    also: vec![],
                    step: format!("Edit {lane}"),
                    agent: "Claude".into(),
                    change,
                    lane: Some(lane),
                    dir: Some(copy),
                });
            }
        }
        for work in jobs {
            let mut result = json!({"exit_code": 0});
            host.complete(&work.id, &mut result).unwrap();
            run.apply(Event::Completed(work.id, result)).unwrap();
        }
        (dir, host, run, waiting)
    }
}

/// Changes of two lanes to one file come in as one: what it shows is what the merge left, and Undo
/// puts back what both lanes had without what waits, never a version someone agreed to or a file the
/// other lane needs (BRUK-924).
#[test]
fn settings_changed_in_two_lanes_are_kept_or_undone_as_they_merged() {
    const START: &str = "a\nb\nc\nd\ne\n";
    const LEFT: &str = "left\nb\nc\nd\ne\n";
    const RIGHT: &str = "a\nb\nc\nd\nright\n";
    const BOTH: &str = "left\nb\nc\nd\nright\n";
    let [start, left, right, both] = [START, LEFT, RIGHT, BOTH].map(Some);
    let lanes = |left, right| Lanes { start, left, right };
    // What waits, by lane, and what Undo leaves, when the lanes merge cleanly into the third.
    for (case, lanes, merged, by, undone) in [
        (
            "both wait",
            lanes([start, left], [start, right]),
            both,
            2,
            start,
        ),
        (
            "left was agreed to",
            lanes([left, left], [start, right]),
            both,
            1,
            left,
        ),
        (
            "right was agreed to",
            lanes([start, left], [right, right]),
            both,
            1,
            right,
        ),
        (
            "only one changed it",
            lanes([start, left], [start, start]),
            left,
            1,
            start,
        ),
        (
            "one agreed, then more",
            lanes([left, both], [start, start]),
            both,
            1,
            left,
        ),
        (
            "both removed it",
            lanes([start, None], [start, None]),
            None,
            2,
            start,
        ),
        (
            "both added the same",
            Lanes {
                start: None,
                left: [None, left],
                right: [None, left],
            },
            left,
            2,
            None,
        ),
    ] {
        let (_dir, mut host, run, mut waiting) = lanes.run();
        host.service(&run, &run.pending()[0]).unwrap().unwrap();
        host.merged_settings(&mut waiting);
        assert_eq!(settings(&host).as_deref(), merged, "{case}");
        let [change] = waiting.as_slice() else {
            panic!("{case}: {waiting:?}");
        };
        assert_eq!(change.also.len() + 1, by, "{case}");
        assert_eq!(change.dir, None, "{case}");
        // Merging again, as a run that goes on does, leaves it as it is.
        let mut again = waiting.clone();
        host.merged_settings(&mut again);
        assert_eq!(again, waiting, "{case}");
        let shown: Vec<_> = change.change.files[0]
            .diff
            .lines
            .iter()
            .map(|line| line.text.trim_start_matches(['+', '-', ' ']).to_owned())
            .collect();
        for line in ["left", "right"] {
            let differs = merged.is_some_and(|m| m.contains(line))
                != undone.is_some_and(|u| u.contains(line));
            if differs {
                assert!(shown.iter().any(|s| s == line), "{case}: {shown:?}");
            }
        }
        change.change.undo(&host.checkout).unwrap();
        assert_eq!(settings(&host).as_deref(), undone, "{case}");
        host.cleanup();
    }

    // Each lane's agreed change is in the merge, so there's no one version to put back.
    let all = Some("left\nb\nmore\nd\nright\n");
    let more = Some("left\nb\nmore\nd\ne\n");
    let (_dir, mut host, run, mut waiting) = lanes([left, more], [right, right]).run();
    host.service(&run, &run.pending()[0]).unwrap().unwrap();
    host.merged_settings(&mut waiting);
    assert_eq!(settings(&host).as_deref(), all);
    let error = waiting[0].change.undo(&host.checkout).unwrap_err();
    assert!(error.contains("more than one lane"), "{error}");
    assert_eq!(settings(&host).as_deref(), all);
}

/// Lanes whose versions conflict wait for someone to resolve it. What is asked about then is the
/// file as they left it, or nothing when that is a version already agreed to (BRUK-924).
#[test]
fn a_resolved_conflict_decides_which_settings_change_waits() {
    let [start, left, right, mine] = ["start\n", "left\n", "right\n", "mine\n"].map(Some);
    for (case, agreed, resolution, expected) in [
        ("keeps right's", start, right, Some(start)),
        ("keeps left's", start, left, Some(start)),
        ("by hand", start, mine, Some(start)),
        ("removes it", start, None, Some(start)),
        ("goes back", start, start, None),
        ("the agreed one stays", left, left, None),
        ("over the agreed one", left, right, Some(left)),
    ] {
        let lanes = Lanes {
            start,
            left: [agreed, left],
            right: [start, right],
        };
        let (_dir, mut host, run, mut waiting) = lanes.run();
        let work = &run.pending()[0];
        assert!(host.service(&run, work).unwrap().is_none(), "{case}");
        host.merged_settings(&mut waiting);
        assert_eq!(waiting.len(), 1, "{case}");
        // Held for the conflict, and opened again.
        let mut host = restored(&host);
        put(&host.checkout, resolution);
        host.service(&run, work).unwrap().unwrap();
        host.merged_settings(&mut waiting);
        let Some(undone) = expected else {
            assert!(waiting.is_empty(), "{case}: {waiting:?}");
            continue;
        };
        assert_eq!(waiting.len(), 1, "{case}");
        assert_eq!(settings(&host).as_deref(), resolution, "{case}");
        waiting[0].change.undo(&host.checkout).unwrap();
        assert_eq!(settings(&host).as_deref(), undone, "{case}");
    }
}

/// Files only one of the lanes changed stay that lane's own change, and a change Git leaves out of
/// the merge isn't asked about where it never arrived (BRUK-924).
#[test]
fn settings_changes_without_a_file_in_common_stay_apart() {
    let (_dir, mut host) = workspace();
    fs::write(host.checkout.join(".git/info/exclude"), ".gemini/\n").unwrap();
    let mut run = start(FLOW);
    let mut waiting = vec![];
    let files = [".claude/settings.json", ".codex/config.toml"];
    for (work, file) in run.pending().to_vec().iter().zip(files) {
        let stack = run.lane_stack(&work.id).unwrap();
        let (copy, _, _) = host.begin(stack.clone(), work, false).unwrap();
        let before = factory_types::AgentSettingsSnapshot::take(&copy);
        for file in [file, ".gemini/settings.json"] {
            fs::create_dir_all(copy.join(file).parent().unwrap()).unwrap();
            fs::write(copy.join(file), "{}").unwrap();
        }
        waiting.push(StepSettingsChange {
            also: vec![],
            step: "Edit".into(),
            agent: "Claude".into(),
            change: before.changes().unwrap(),
            lane: Some(stack[0].id.clone()),
            dir: Some(copy),
        });
    }
    for work in run.pending().to_vec() {
        let mut result = json!({"exit_code": 0});
        host.complete(&work.id, &mut result).unwrap();
        run.apply(Event::Completed(work.id, result)).unwrap();
    }
    host.service(&run, &run.pending()[0]).unwrap().unwrap();
    host.merged_settings(&mut waiting);
    let paths: Vec<Vec<_>> = waiting.iter().map(|w| w.change.paths().collect()).collect();
    assert_eq!(paths, [[files[0]], [files[1]]]);
    waiting[0].change.undo(&host.checkout).unwrap();
    assert!(!host.checkout.join(files[0]).exists());
    assert!(host.checkout.join(files[1]).exists());
}

/// Lanes read from a checkpoint name their folders themselves. None but the run's own are used
/// (BRUK-924).
#[test]
fn lanes_of_a_checkpoint_keep_to_the_runs_own_folders() {
    let (dir, mut host) = workspace();
    let mut run = start(FLOW);
    edit(&mut host, &mut run, false);
    let (root, checkout, copies) = (host.root.clone(), host.checkout.clone(), host.copies());
    let check = |host: &ChartLanes, copies: &[LaneCopy]| {
        restored(host).check_folders(&root, &checkout, copies)
    };
    check(&host, &copies).unwrap();
    assert!(
        check(&host, &copies[..1]).is_err(),
        "a copy it doesn't list"
    );
    let elsewhere = dir.path().join("elsewhere");
    let edits: [fn(&mut ChartLanes, &Path); 4] = [
        |host, dir| host.root = dir.to_path_buf(),
        |host, dir| host.checkout = dir.to_path_buf(),
        |host, dir| host.blocks.values_mut().next().unwrap().parent = dir.to_path_buf(),
        |host, dir| {
            let block = host.blocks.values_mut().next().unwrap();
            block.copies.values_mut().next().unwrap().dir = dir.to_path_buf();
        },
    ];
    for edit in edits {
        let mut other = restored(&host);
        edit(&mut other, &elsewhere);
        assert!(check(&other, &other.copies()).is_err());
    }
    host.cleanup();
}

#[test]
fn unresolved_join_survives_restore_and_never_reapplies_merge() {
    let (_dir, mut host) = workspace();
    let mut run = start(FLOW);
    edit(&mut host, &mut run, true);
    let work = &run.pending()[0];
    assert!(host.service(&run, work).unwrap().is_none());
    let mut reopened = restored(&host);
    assert_eq!(reopened.conflict().unwrap().files[0].path, "source");
    assert!(reopened.copies().iter().all(|c| c.dir.exists()));
    assert!(reopened.service(&run, work).unwrap().is_none());
    let path = reopened.checkout.join("source");
    fs::write(&path, "custom resolution\n").unwrap();
    let result = reopened.service(&run, work).unwrap().unwrap();
    assert_eq!(result["conflicts"], json!([]));
    assert!(reopened.conflict().is_none());
    assert_eq!(fs::read_to_string(path).unwrap(), "custom resolution\n");
    reopened.cleanup();
}

#[test]
fn explicit_handler_verifies_selected_tree_in_a_separate_request() {
    let (_dir, mut host) = workspace();
    let mut run = start(&FLOW.replace(
        "      onDone: {target: done}",
        r#"      onDone:
        - guard: {type: bruk.has_conflicts}
          target: verify
        - target: done
  verify:
    invoke:
      id: keep
      src: bruk.verify_resolution
      input: {block: workers, conflicts: "{{ steps.apply.conflicts }}", keep: right}
      onDone: {target: done}"#,
    ));
    edit(&mut host, &mut run, true);
    let job = run.pending()[0].clone();
    let result = host.service(&run, &job).unwrap().unwrap();
    assert_eq!(result["files"], json!(["source"]));
    assert!(host.conflict().is_none());
    run.apply(Event::Completed(job.id, result)).unwrap();
    let mut host = restored(&host);
    let verify = host.service(&run, &run.pending()[0]).unwrap().unwrap();
    assert_eq!(verify["resolved"], true);
    assert_eq!(
        fs::read_to_string(host.checkout.join("source")).unwrap(),
        "b\n"
    );
    host.cleanup();
}

#[test]
fn cancellation_acknowledgment_suppresses_partial_diff_and_precedes_merge() {
    let (_dir, mut host) = workspace();
    let yaml = FLOW
        .replace(
            "          done: {type: final}",
            r#"          done:
            type: final
            entry: [{type: bruk.lane, params: {status: ok}}]"#,
        )
        .replace(
            "    onDone: {target: merge}",
            r#"    always: {guard: {type: bruk.lane_succeeded}, target: stopping}
  stopping:
    invoke: {id: wait, src: bruk.await_stops, input: {block: workers}, onDone: {target: merge}}"#,
        )
        .replace("[left, right]", "[left]");
    let mut run = start(&yaml);
    let (tx, events) = crate::recording::EventSender::channel(0);
    host.tx = Some(tx);
    let first = run.pending()[0].clone();
    let loser = run.pending()[1].clone();
    for work in [&first, &loser] {
        let (dir, _, _) = host
            .begin(run.lane_stack(&work.id).unwrap(), work, false)
            .unwrap();
        fs::write(dir.join(&work.invoke_id), "edited\n").unwrap();
    }
    host.complete(&first.id, &mut json!({})).unwrap();
    run.apply(Event::Completed(first.id, json!({}))).unwrap();
    host.cancel(&loser.id);
    let wait = &run.pending()[0];
    assert!(host.service(&run, wait).unwrap().is_none());
    let mut restored = restored(&host);
    assert!(restored.service(&run, wait).unwrap().is_none());
    restored.acknowledged_after_recovery();
    assert!(restored.service(&run, wait).unwrap().is_some());
    host.stopped(&loser.id);
    assert!(events.try_iter().any(|(_,event)|matches!(event,RunnerEvent::LaneDiffUpdated{lane,diffs,..} if lane=="right" && diffs.is_empty())));
    let result = host.service(&run, wait).unwrap().unwrap();
    run.apply(Event::Completed(wait.id.clone(), result))
        .unwrap();
    host.service(&run, &run.pending()[0]).unwrap().unwrap();
    assert!(!host.checkout.join("b").exists());
    host.cleanup();
}

#[test]
fn missing_git_failed_merge_and_read_only_writes_cannot_leak() {
    let temp = tempfile::tempdir().unwrap();
    let mut host = ChartLanes::new(temp.path().join("run"), temp.path().to_owned());
    let mut run = start(FLOW);
    assert!(
        host.begin(
            run.lane_stack(&run.pending()[0].id).unwrap(),
            &run.pending()[0],
            false
        )
        .is_err()
    );
    let (_dir, mut host) = workspace();
    edit(&mut host, &mut run, false);
    let copy = host.copies()[0].dir.clone();
    lanes::remove_copy(&copy);
    assert!(host.service(&run, &run.pending()[0]).is_err());
    assert!(!host.checkout.join("a").exists() && !host.checkout.join("b").exists());
    host.cleanup();
    let run = start(&FLOW.replace("command: prepare", "command: prepare, writes: false"));
    let job = &run.pending()[0];
    let (dir, copy, shared) = host
        .begin(run.lane_stack(&job.id).unwrap(), job, true)
        .unwrap();
    assert!(copy.is_none() && shared);
    fs::write(dir.join("source"), "accidental\n").unwrap();
    let error = host.complete(&job.id, &mut json!({})).unwrap_err();
    assert!(error.message.contains("writes: false"));
    assert_eq!(
        fs::read_to_string(dir.join("source")).unwrap(),
        "original\n"
    );
}
