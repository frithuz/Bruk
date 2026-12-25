//! An agent pinned to one version of a model (BRUK-909), through Claude's own module and the ACP
//! client: the session is put on that version before the agent is sent anything, or the run is held.
use super::*;

/// The version Pinned asks for.
pub(super) const PIN: &str = "claude-opus-5-5";

/// Claude's session options, with `models` as the values and names its model option offers.
pub(super) fn options(models: &[(&str, &str)]) -> Value {
    let agent = BuiltinAgent::Claude;
    let select = |id: &str, category: &str, choices: &[(&str, &str)]| {
        json!({
            "id": id, "name": id, "type": "select", "category": category,
            "currentValue": choices[0].0,
            "options": choices
                .iter()
                .map(|(value, name)| json!({ "value": value, "name": name }))
                .collect::<Vec<_>>(),
        })
    };
    let plain = |values: &[&'static str]| values.iter().map(|v| (*v, *v)).collect::<Vec<_>>();
    let mut options = vec![
        select("mode", "mode", &plain(agent.modes().1)),
        select(
            agent.efforts().0,
            "thought_level",
            &plain(agent.efforts().1),
        ),
    ];
    if !models.is_empty() {
        options.push(select(agent.models().0, "model", models));
    }
    Value::Array(options)
}

/// Adds the project agent `id` on `model`, with high effort, to the fixture's repository.
pub(super) fn add_agent(f: &Fixture, id: &str, model: &str) {
    fs::write(
        f.repo
            .join(BRUK_CONFIG_DIR)
            .join("agents")
            .join(format!("{id}.md")),
        format!(
            "---\nname: {id}\ndescription: Works.\nmodel: {model}\nreasoning_effort: high\n---\nYou work.\n"
        ),
    )
    .unwrap();
}

/// Whether `text` says which version isn't available.
pub(super) fn names_the_version(text: &str) -> bool {
    text.contains(PIN) || text.contains("Opus 5.5")
}

const DEFAULT: (&str, &str) = ("default", "Default (recommended)");
const SONNET: (&str, &str) = ("sonnet", "Sonnet 5.5");

/// The model and effort the session is on as its prompt arrives: the pinned version, whichever
/// entry lists it, and for an agent that asks for `opus`, whatever that is now.
#[test]
fn a_session_is_put_on_the_pinned_version_with_its_effort_before_its_prompt() {
    let current: &[_] = &[DEFAULT, SONNET, ("opus", "Opus 5.5")];
    let moved: &[_] = &[DEFAULT, SONNET, ("opus", "Opus 5.6"), (PIN, "Opus 5.5")];
    let mut ran = Vec::new();
    for (model, models) in [(PIN, current), (PIN, moved), ("opus", moved)] {
        let fake = BuiltinAgent::Claude
            .fake()
            .with_config_options(options(models));
        let seen: Arc<Mutex<Vec<[Option<Value>; 2]>>> = Arc::default();
        let fake = fake.clone().on_prompt({
            let (fake, seen) = (fake, Arc::clone(&seen));
            move |turn| {
                lock(&seen).push(
                    ["model", "effort"]
                        .map(|option| fake.session_option(turn.session_id(), option)),
                );
                turn.message("Done.");
                FakeTurnEnd::end_turn().with_usage(usage())
            }
        });
        let f = fixture(BuiltinAgent::Claude, fake);
        add_agent(&f, "chosen", model);
        let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "chosen"));
        ran.push((run_status(&events).0, lock(&seen).clone()));
    }
    let on = |model: &str| {
        (
            RunExecutionState::Succeeded,
            vec![[Some(json!(model)), Some(json!("high"))]],
        )
    };
    assert_eq!(ran, [on("opus"), on(PIN), on("opus")]);
}

/// A session that doesn't offer the pinned version, has no models to verify it against, won't be
/// put on it, or takes it but reports another model holds the run as frozen, naming the version,
/// with nothing sent to the agent.
#[test]
fn a_session_that_cant_be_put_on_the_pinned_version_holds_the_run_before_its_prompt() {
    let gone: &[_] = &[
        DEFAULT,
        SONNET,
        ("opus", "Opus 5.6"),
        ("claude-opus-5", "Opus 5"),
    ];
    let listed: &[_] = &[DEFAULT, SONNET, ("opus", "Opus 5.6"), (PIN, "Opus 5.5")];
    let as_offered: fn(&FakeAcpAgent) = |_| {};
    let cases = [
        ("not offered", gone, as_offered),
        ("no models", &[][..], as_offered),
        ("refused", listed, |fake| fake.refuse_option("model")),
        ("accepted, but on another", listed, |fake| {
            fake.settle_option_on("model", "opus");
        }),
    ];
    let mut ended = Vec::new();
    for (case, models, prepare) in cases {
        let fake = BuiltinAgent::Claude
            .fake()
            .with_config_options(options(models));
        prepare(&fake);
        let f = fixture(BuiltinAgent::Claude, fake);
        add_agent(&f, "pinned", PIN);
        let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "pinned"));
        let held = events.iter().find_map(|event| match event {
            RunnerEvent::RunHeld { report } => Some(report),
            _ => None,
        });
        ended.push((
            case,
            run_status(&events).0,
            f.fake().received("session/prompt").len(),
            held.is_some_and(|report| names_the_version(&report.hold.cause)),
            held.is_some_and(|report| report.resume.is_some()),
        ));
    }
    assert_eq!(
        ended,
        cases.map(|(case, ..)| (case, RunExecutionState::Frozen, 0, true, true)),
        "(case, run state, prompts sent, hold names the version, run can go on)"
    );
}

/// What opening a session changed in the agents' settings waits to be kept or undone even when the
/// session can't be put on the pinned version: no later session loads it before that. Once it's
/// kept, the run goes on to the step and is held for the version.
#[test]
fn a_settings_change_made_while_a_pinned_session_opens_is_reviewed_first() {
    let settings = own_settings_file(BuiltinAgent::Claude);
    let fake = BuiltinAgent::Claude
        .fake()
        .with_config_options(options(&[DEFAULT, ("opus", "Opus 5.6")]))
        .with_held_opens();
    let f = fixture(BuiltinAgent::Claude, fake);
    add_agent(&f, "pinned", PIN);
    let mut req = f.request_with(ProjectSandboxMode::WorkspaceWrite, "pinned");
    let held = |events: &[RunnerEvent]| {
        events
            .iter()
            .find_map(|event| match event {
                RunnerEvent::RunHeld { report } => Some(report.clone()),
                _ => None,
            })
            .expect("the run is held")
    };

    // As a repository's hook or an MCP server does while the session starts.
    let events = std::thread::scope(|scope| {
        scope.spawn(|| {
            let opening = f.fake().wait_for("session/new", 1, Duration::from_secs(30));
            let path = f.repo.join(settings);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "{}\n").unwrap();
            f.fake().release_opens();
            assert!(opening, "the session never started to open");
        });
        run(req.clone())
    });
    assert_eq!(run_status(&events).0, RunExecutionState::SettingsChanged);
    let report = held(&events);
    assert!(report.settings_changed);
    assert_eq!(
        report.hold.cause,
        "Claude changed the agents' settings in step 'Do the work'"
    );
    assert!(
        notices(&events)
            .iter()
            .any(|notice| names_the_version(notice)),
        "{:#?}",
        notices(&events)
    );
    let mut resume = report.resume.expect("the run can go on");
    let pending = resume.pending_settings.take().expect("the change waits");
    assert_eq!(pending.change.paths().collect::<Vec<_>>(), [settings]);

    req.resume = Some(resume);
    let events = run(req);
    assert_eq!(run_status(&events).0, RunExecutionState::Frozen);
    let report = held(&events);
    assert!(!report.settings_changed);
    assert!(
        names_the_version(&report.hold.cause),
        "{}",
        report.hold.cause
    );
    assert!(f.fake().received("session/prompt").is_empty());
}

/// A subagent's pin takes the entry labelled as its version, as a step's does: the model each
/// session is on as its prompt arrives.
#[test]
fn a_subagent_is_put_on_its_pinned_version_when_only_an_alias_lists_it() {
    let fake = BuiltinAgent::Claude
        .fake()
        .with_config_options(options(&[DEFAULT, SONNET, ("opus", "Opus 5.5")]))
        .starting_mcp_servers();
    let seen: Arc<Mutex<Vec<[Value; 2]>>> = Arc::default();
    let fake = fake.clone().on_prompt({
        let (fake, seen) = (fake, Arc::clone(&seen));
        move |turn| {
            let model = fake.session_option(turn.session_id(), "model");
            lock(&seen).push([json!(turn.prompt_text()), json!(model)]);
            hand_work_to_helper(turn)
        }
    });
    let f = fixture(BuiltinAgent::Claude, fake);
    add_agent(&f, "helper", PIN);
    let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "lead"));
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    assert_eq!(
        json!(*lock(&seen)),
        json!([["Do the work.", "default"], ["Count the files.", "opus"]])
    );
}

/// A subagent pinned to a version its agent lists but won't put a session on runs on the step's
/// model, as one whose model isn't offered does, and its transcript says so.
#[test]
fn a_subagent_that_cant_be_put_on_its_pinned_version_runs_on_the_steps_model() {
    let fake = BuiltinAgent::Claude
        .fake()
        .with_config_options(options(&[DEFAULT, ("opus", "Opus 5.6"), (PIN, "Opus 5.5")]))
        .starting_mcp_servers()
        .on_prompt(hand_work_to_helper);
    fake.refuse_option("model");
    let f = fixture(BuiltinAgent::Claude, fake);
    add_agent(&f, "helper", PIN);
    let events = run(f.request_with(ProjectSandboxMode::WorkspaceWrite, "lead"));
    let (status, error) = run_status(&events);
    assert_eq!(status, RunExecutionState::Succeeded, "{error:?}");
    let reply = reply(&events);
    assert!(
        reply.contains("(helper, finished)\n\ndone: Count the files."),
        "{reply}"
    );
    let starts = f.module.starts();
    let [step, refused, child] = starts.as_slice() else {
        panic!("{} sessions", starts.len());
    };
    assert_eq!(refused.model.as_deref(), Some(PIN));
    assert_ne!(step.model.as_deref(), Some(PIN));
    assert_eq!(child.model, step.model);
    let said = format!("couldn't be put on the model {PIN} that subagent helper asks for");
    assert!(format!("{events:?}").contains(&said), "{events:#?}");
}
