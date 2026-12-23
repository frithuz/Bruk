//! A project agent pinned to one version of a model (BRUK-909) runs that version, with the effort
//! it's configured with, whichever ID the provider lists it under, in runs people start and those
//! intake does. While Bruk can't tell that the version is there, nothing is sent.
use super::*;
use factory_core::RunExecutionState;

/// The version the project's Pinned agent asks for.
const PIN: &str = "claude-opus-5-5";
/// The step its workflows start with, and what each of their agents is asked.
const PROMPT: &str = "Review built";
const VERIFIED: &str = "Verified Claude 1.2.0, signed in as me@example.com.";

/// `opus` is Opus 5.5, which has no entry of its own.
fn alias_is_the_version() -> Vec<SelectChoice> {
    vec![
        SelectChoice::new("sonnet", "Sonnet 5.5"),
        SelectChoice::new("opus", "Opus 5.5"),
    ]
}

/// `opus` has moved on to Opus 5.6, and Opus 5.5 has an entry of its own.
fn alias_moved_on() -> Vec<SelectChoice> {
    vec![
        SelectChoice::new("sonnet", "Sonnet 5.5"),
        SelectChoice::new("opus", "Opus 5.6"),
        SelectChoice::new(PIN, "Opus 5.5"),
    ]
}

/// `opus` has moved on to Opus 5.6, and what else is listed only looks like Opus 5.5.
fn version_gone() -> Vec<SelectChoice> {
    vec![
        SelectChoice::new("sonnet", "Sonnet 5.5"),
        SelectChoice::new("opus", "Opus 5.6"),
        SelectChoice::new("claude-opus-5", "Opus 5"),
    ]
}

/// A selector for text in `banner` that names the version that isn't available.
fn naming_the_version(banner: &str) -> String {
    format!(r"id:{banner} >> text:/claude-opus-5-5|Opus 5\.5/")
}

/// Writes the project agents Pinned, on [`PIN`], and Follower, on the alias `opus`, and the
/// workflow `review-it` to `repo_dir`: a shell step, a gate when `gate`, then a step for each of
/// `agents`, the first titled Review.
fn write_pinned_workflow(repo_dir: &Path, gate: bool, agents: &[&str]) {
    let definitions = repo_dir.join(".agents/bruk");
    std::fs::create_dir_all(definitions.join("agents")).unwrap();
    std::fs::create_dir_all(definitions.join("workflows")).unwrap();
    for (id, model, effort) in [("pinned", PIN, "high"), ("follower", "opus", "low")] {
        std::fs::write(
            definitions.join(format!("agents/{id}.md")),
            format!(
                "---\nname: {id}\ndescription: Reviews.\nprovider: claude\nmodel: {model}\nreasoning_effort: {effort}\n---\nYou review.\n"
            ),
        )
        .unwrap();
    }
    let mut states = String::new();
    if gate {
        states.push_str(
            "  Check:\n    invoke: {id: check, src: bruk.gate, input: {prompt: 'Go on to the review?'}, onDone: {target: Review}}\n",
        );
    }
    for (index, agent) in agents.iter().enumerate() {
        let title = |index: usize| match index {
            0 => "Review".to_owned(),
            _ => format!("Review{index}"),
        };
        let next = if index + 1 < agents.len() {
            title(index + 1)
        } else {
            "done".to_owned()
        };
        states.push_str(&format!(
            "  {}:\n    invoke:\n      id: review{index}\n      src: bruk.agent\n      input: {{agent: {agent}, prompt: \"Review {{{{ steps.build.output }}}}\"}}\n      onDone: {{target: {next}}}\n",
            title(index)
        ));
    }
    let first = if gate { "Check" } else { "Review" };
    std::fs::write(
        definitions.join("workflows/review-it.yaml"),
        format!(
            "id: review-it\nmeta: {{bruk: {{name: review-it, inputs: {{issue: {{type: issue}}}}}}}}\ninitial: Build\nstates:\n  Build:\n    invoke: {{id: build, src: bruk.shell, input: {{command: echo built}}, onDone: {{target: {first}}}}}\n{states}  done: {{type: final}}\n"
        ),
    )
    .unwrap();
}

/// The model and effort of each session `fake` opened from the `from`th on.
fn sessions_from(fake: &Fake, from: usize) -> Vec<(String, String)> {
    fake.state().sessions[from..]
        .iter()
        .map(|session| {
            (
                session.model.clone().unwrap_or_default(),
                session.reasoning_effort.clone().unwrap_or_default(),
            )
        })
        .collect()
}

/// Checks that `session` asked for Opus 5.5 while `opus` was that version, by either of its
/// names, with Pinned's effort.
fn assert_on_the_version_or_its_alias((model, effort): &(String, String)) {
    assert!(
        [PIN, "opus"].contains(&model.as_str()),
        "the pinned agent ran on {model:?}"
    );
    assert_eq!(effort, "high");
}

/// Waits for Claude's check at launch to be saved, with the models it listed.
fn wait_for_first_check(app: &mut App, db_path: &Path) {
    wait_until(app, "checking Claude at launch", || {
        saved_check(db_path) == Some(ready_as("me@example.com"))
    });
}

/// Starts `review-it` on the Workflows page, which must not be holding it back.
fn start_unheld_run(app: &mut App) {
    app.press("id:sidebar-workflows-1").unwrap();
    app.wait_for_within("id:wfo-row-review-it", WAIT).unwrap();
    assert!(
        !app.screen().matches("id:wfo-row-review-it-held").unwrap(),
        "the pinned workflow is held back though Claude offers Opus 5.5"
    );
    start_run(app, "review-it");
}

/// While `opus` is Opus 5.5, an agent pinned to that version runs, with its effort. Once the alias
/// moves on, the pinned agent stays on 5.5, and the one that asks for `opus` moves with it.
#[test]
fn a_pinned_agent_stays_on_its_version_when_the_alias_moves_on() {
    let fake = Fake::ready();
    fake.state().models = alias_is_the_version();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("pinned-manual");
    write_pinned_workflow(&repo_dir, false, &["pinned", "follower"]);
    let mut app = start_with_claude(db_path.clone());
    wait_for_first_check(&mut app, &db_path);
    link_project(&mut app, "pinned-manual", &repo_dir);

    let follower = ("opus".to_owned(), "low".to_owned());
    start_unheld_run(&mut app);
    wait_for_run_saved(&mut app, 1, RunExecutionState::Succeeded);
    let sessions = sessions_from(&fake, 0);
    assert_eq!(sessions.len(), 2, "{sessions:?}");
    assert_on_the_version_or_its_alias(&sessions[0]);
    assert_eq!(sessions[1], follower);

    fake.state().models = alias_moved_on();
    check_claude_again(&mut app, VERIFIED);
    start_unheld_run(&mut app);
    wait_for_run_saved(&mut app, 2, RunExecutionState::Succeeded);
    assert_eq!(
        sessions_from(&fake, 2),
        [(PIN.to_owned(), "high".to_owned()), follower]
    );
    assert_eq!(fake.prompt_texts(), [PROMPT; 4]);
}

/// Issue intake starts a pinned agent's workflow as a person does: on Opus 5.5, with its effort,
/// both while `opus` is that version and once the alias has moved on.
#[test]
fn intake_runs_a_pinned_agent_on_its_version_before_and_after_the_alias_moves() {
    for (name, models, moved) in [
        ("intake-current", alias_is_the_version(), false),
        ("intake-moved", alias_moved_on(), true),
    ] {
        let fake = Fake::ready();
        fake.state().models = models;
        let _modules = with_fake_and_issues(&fake);
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let repo_dir = temp.path().join(name);
        write_pinned_workflow(&repo_dir, false, &["pinned"]);
        add_intake_project(&db_path, name, &repo_dir, "review-it");
        let mut app = start_with_claude(db_path.clone());
        wait_for_first_check(&mut app, &db_path);

        sync_intake(&mut app);
        wait_started_by_itself(&mut app, &db_path, &fake);
        let sessions = sessions_from(&fake, 0);
        assert_eq!(sessions.len(), 1, "{name}: {sessions:?}");
        assert_on_the_version_or_its_alias(&sessions[0]);
        if moved {
            assert_eq!(sessions[0].0, PIN, "{name}");
        }
    }
}

/// An issue for a pinned agent's workflow waits, naming the version, while Claude has listed no
/// models to check it against, and while it lists only other versions. It starts by itself once
/// the version is listed, though only as `opus`.
#[test]
fn an_issue_for_a_pinned_agent_waits_until_its_version_can_be_verified() {
    let fake = Fake::ready();
    let _modules = with_fake_and_issues(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("intake-unverified");
    write_pinned_workflow(&repo_dir, false, &["pinned"]);
    add_intake_project(&db_path, "intake-unverified", &repo_dir, "review-it");
    let mut app = start_with_claude(db_path.clone());
    wait_for_first_check(&mut app, &db_path);
    assert_eq!(saved_models(&db_path), Vec::<String>::new());

    let names_it = naming_the_version("wq-inspector-held-banner");
    sync_intake(&mut app);
    wait_held_back(&mut app, &db_path, &fake, "Frozen", &names_it);

    fake.state().models = version_gone();
    check_claude_again(&mut app, VERIFIED);
    sync_intake(&mut app);
    wait_held_back(&mut app, &db_path, &fake, "Frozen", &names_it);

    fake.state().models = alias_is_the_version();
    check_claude_again(&mut app, VERIFIED);
    wait_started_by_itself(&mut app, &db_path, &fake);
    assert_on_the_version_or_its_alias(&sessions_from(&fake, 0)[0]);
}

/// A run already going stops before its pinned agent's step when the alias moves on and Opus 5.5
/// is no longer listed, with nothing sent, and says which version is missing. Listed again, under
/// an ID of its own, Resume goes on with it.
#[test]
fn a_run_stops_before_a_pinned_step_while_its_version_is_gone() {
    let fake = Fake::ready();
    fake.state().models = alias_is_the_version();
    let _modules = with_fake(&fake);
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("factory.db");
    let repo_dir = temp.path().join("pinned-gone");
    write_pinned_workflow(&repo_dir, true, &["pinned"]);
    let mut app = start_with_claude(db_path.clone());
    wait_for_first_check(&mut app, &db_path);
    link_project(&mut app, "pinned-gone", &repo_dir);

    start_unheld_run(&mut app);
    app.wait_for_within("id:wf-approve-gate-btn", WAIT).unwrap();
    fake.state().models = version_gone();
    check_claude_again(&mut app, VERIFIED);
    app.press("id:wf-approve-gate-btn").unwrap();
    wait_held(&mut app, "Frozen", &naming_the_version("wf-held-banner"));
    assert!(fake.prompt_texts().is_empty());
    assert!(fake.state().sessions.is_empty());

    fake.state().models = alias_moved_on();
    check_claude_again(&mut app, VERIFIED);
    resume_and_finish(
        &mut app,
        "Everything this run needs is reachable again. Resume to go on from step 'Review', or restart it fresh.",
        "review-it",
        3,
    );
    assert_eq!(
        sessions_from(&fake, 0),
        [(PIN.to_owned(), "high".to_owned())]
    );
    assert_eq!(fake.prompt_texts(), [PROMPT]);
}
