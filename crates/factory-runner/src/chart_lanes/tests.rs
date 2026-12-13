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
    let (tx, events) = std::sync::mpsc::channel();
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
    assert!(events.try_iter().any(|event|matches!(event,RunnerEvent::LaneDiffUpdated{lane,diffs,..} if lane=="right" && diffs.is_empty())));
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
