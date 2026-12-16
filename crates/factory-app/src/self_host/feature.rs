//! Run the bundled local feature workflow offline. The fixture owns the project,
//! worker replies and operator choices. Bruk owns the frozen workflow, scoped
//! conversations, versioned inputs, resume point and all routing decisions.
use super::*;
use factory_config::BrukHome;
use factory_storage::JournalStore;
use factory_types::ProjectId;
use factory_workflow_runtime::{
    artifact::{Capture, Directory},
    checkpoint::HostState,
    conversation::{Conversation, Identity, State},
    journal::{Destination, Journal, Phase, Store},
    session::Session,
};
use factory_workflows::{
    GateAnswer,
    catalog::{Catalog, builtins},
    machine::{Event, Status, Work},
    registry::Registry as WorkflowRegistry,
};
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf, sync::Mutex};

type Check<T = ()> = Result<T, Box<dyn std::error::Error>>;
const FLOW: &str = "builtin/local-feature";
const CLI: &str = ". ./label.sh\nlabel \"$1\"\n";
const INITIAL: &str = "label() { printf '%s\\n' \"$1\"; }\n";
const REWORK: &str = "Cover repeated spaces between words";
const SCOPE: &str = "Normalize command line labels";
const DIAGNOSTIC: &str = "Clarify the whitespace assertion diagnostic";

fn git(repo: &Path, args: &[&str]) -> Check<String> {
    let result = isolated("/usr/bin/git", repo)
        .args(args.iter().copied())
        .run()?;
    if !result.success() {
        return Err(result.stderr_text().to_string().into());
    }
    Ok(result.stdout_text().trim_end().into())
}

fn setup(repo: &Path, dir: &Path) -> Check<Value> {
    fs::create_dir(dir)?;
    fs::write(repo.join("label.sh"), INITIAL)?;
    fs::write(repo.join("cli.sh"), CLI)?;
    fs::write(repo.join("tests.sh"), ". ./label.sh\n")?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-m", "Offline label project"])?;
    git(
        repo,
        &[
            "worktree",
            "add",
            "-qb",
            "feature",
            dir.join("work").to_str().ok_or("path")?,
        ],
    )?;
    Ok(json!({
        "issue":{"key":"EXAMPLE-1","title":"Normalize labels","body":"\"Uppercase words and normalize spaces.\""},
        "build_command":"for f in *.sh; do sh -n \"$f\" || exit 1; done",
        "focused_command":"sh -e tests.sh",
        "test_command":"sh -e tests.sh && sh -e test_cli.sh"
    }))
}

fn scripted_reply(
    work: &Work,
    input: &Path,
    dir: &Path,
    prompt: &str,
    phase: &Value,
) -> Check<Value> {
    let read = |key: &str| -> Check<Value> {
        Ok(serde_json::from_slice(&fs::read(
            input.join(format!("{key}.json")),
        )?)?)
    };
    let revised = input.join("previous.json").exists();
    let tests = json!([
        {"criterion":"AC-1","layer":"unit","path":"tests.sh","test":"trim","expected":"Trim outer spaces"},
        {"criterion":"AC-2","layer":"unit","path":"tests.sh","test":"upper","expected":"Uppercase with one separator"}
    ]);
    match work.invoke_id.as_str() {
        "interview" => {
            if read("brief")?["body"] != "Uppercase words and normalize spaces." {
                return Err("wrong issue".into());
            }
            return Ok(
                json!({"user":"CLI user","problem":"Uneven spaces","outcome":SCOPE,"success_signal":"One separator",
                "scope":[SCOPE],"non_goals":["Styling"],"delegated":["Implementation"],"reserved":["Scope"],
                "decisions":["Uppercase words"],"evidence":["cli.sh"]}),
            );
        }
        "groom" => {
            if revised && !prompt.contains("Name the CLI") {
                return Err("lost ticket revision".into());
            }
            return Ok(
                json!({"title":if revised {"Normalize CLI labels"} else {"Normalize labels"},
                "criteria":[{"id":"AC-1","scope":SCOPE,"outcome":tests[0]["expected"]},
                            {"id":"AC-2","scope":SCOPE,"outcome":tests[1]["expected"]}]}),
            );
        }
        "plan" => {
            if read("ticket")?["title"] != "Normalize CLI labels"
                || (revised && !prompt.contains("Use a pure function"))
            {
                return Err("lost ticket or plan revision".into());
            }
            return Ok(
                json!({"approach":if revised {"Use a pure function"} else {"Normalize strings"},
                "infrastructure":"Reuse shell checks","integration":"Print a CLI label",
                "slices":[{"id":1,"title":"Labels","tests":tests}]}),
            );
        }
        "edit" if read("plan")?["approach"] == "Use a pure function" => {}
        _ => return Err("unexpected editor or unapproved plan".into()),
    }
    let retry = input.join("rejected.txt").exists();
    if retry && !prompt.contains("Build failed") {
        return Err("missing failed build diagnostic".into());
    }
    let rework = input.join("rework.json").exists();
    if rework && (read("rework")?["reason"] != REWORK || !prompt.contains(REWORK)) {
        return Err("lost rework instruction".into());
    }
    let first = input.join("active.json").exists() && read("active")?["slice"] == 1;
    let path = dir.join("tests.sh");
    let current = fs::read_to_string(&path)?;
    Ok(match phase.as_str().ok_or("missing phase")? {
        "infrastructure" => json!({"summary":"Reuse shell checks","paths":[]}),
        "red" => {
            let (name, value, expected, message) = if first {
                ("trim", " Q ", "Q", "trim")
            } else if rework {
                ("upper", "a  b", "A B", "separator")
            } else {
                ("upper", "a b", "A B", "upper")
            };
            let mut reply = json!({"tests":[{"test":name,"path":"tests.sh","failure":message}]});
            let mut script = current;
            if first {
                script = ". ./label.sh\n".into();
                if !retry {
                    script.push_str("if ;\n");
                }
                reply["split"] = json!({"reason":"Trim before formatting",
                    "parts":[{"title":"Trim","tests":[1]},{"title":"Uppercase","tests":[2]}]});
            }
            script.push_str(&format!(
                "[ \"$(label '{value}')\" = '{expected}' ] || {{ echo '{message}' >&2; exit 1; }}\n"
            ));
            fs::write(path, script)?;
            reply
        }
        "green" => {
            let filter = if first {
                "sed 's/^ *//;s/ *$//'"
            } else if rework {
                "awk '{$1=$1; print toupper($0)}'"
            } else {
                "sed 's/^ *//;s/ *$//' | tr '[:lower:]' '[:upper:]'"
            };
            fs::write(
                dir.join("label.sh"),
                format!("label() {{ printf '%s\\n' \"$1\" | {filter}; }}\n"),
            )?;
            let mut reply = json!({"summary":"Normalize labels","paths":["label.sh"]});
            if first {
                fs::write(path, current.replace("'trim'", "'trim outer spaces'"))?;
                reply["test_reasons"] = json!({"tests.sh":DIAGNOSTIC});
                reply["paths"] = if retry {
                    fs::write(dir.join("cli.sh"), CLI)?;
                    json!(["label.sh", "tests.sh"])
                } else {
                    fs::write(dir.join("cli.sh"), "if ;\n")?;
                    json!(["label.sh", "tests.sh", "cli.sh"])
                };
            }
            reply
        }
        "refactor" => json!({"summary":"No extraction needed","paths":[]}),
        "integration" => {
            let cli = dir.join("test_cli.sh");
            let paths = if cli.exists() {
                vec![]
            } else {
                fs::write(cli, "[ \"$(sh cli.sh ' a b ')\" = 'A B' ]\n")?;
                vec!["test_cli.sh"]
            };
            json!({"summary":"Exercise CLI","paths":paths,"e2e":{"path":"test_cli.sh","test":"CLI"}})
        }
        _ => return Err("unexpected phase".into()),
    })
}

fn isolated(program: &str, cwd: &Path) -> ChildCommand {
    ChildCommand::new(program)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .timeout(LIMIT)
}

pub(super) fn exercise(
    root: &Path,
    repo: &Path,
    db: ProjectDatabase,
    project: ProjectId,
) -> Result<(), &'static str> {
    run(root, repo, db, project).map_err(|err| {
        eprintln!("Local feature fixture: {err}");
        "local feature workflow"
    })
}

struct Fixture {
    dir: PathBuf,
    artifacts: PathBuf,
    store: Arc<JournalStore>,
    session: Session,
    host: HostState,
    journal: Journal,
    db: Arc<Mutex<ProjectDatabase>>,
    project: ProjectId,
    decisions: BTreeSet<String>,
    ticket: Vec<Value>,
    plan: Vec<Value>,
    visits: Vec<Value>,
    reviews: Vec<Value>,
    rejected: Vec<String>,
}

fn run(root: &Path, repo: &Path, db: ProjectDatabase, project: ProjectId) -> Check {
    let dir = root.join("feature fixture");
    let inputs = setup(repo, &dir)?;
    let catalog = Catalog::load(None, &builtins(), &[], WorkflowRegistry::default());
    let db = Arc::new(Mutex::new(db));
    let store = Arc::new(JournalStore::new(db.clone(), project));
    let mut session = Session::start(
        catalog.freeze(FLOW)?,
        &catalog.registry,
        "offline-feature",
        inputs,
        0,
    )?;
    session.execution.bind_artifact_store(store.clone());
    let host = HostState::default();
    let journal = Journal::start(&session, &host, store.as_ref(), &[])?;
    let mut fixture = Fixture {
        dir,
        artifacts: BrukHome::at(root).artifacts_dir(),
        store,
        session,
        host,
        journal,
        db,
        project,
        decisions: BTreeSet::new(),
        ticket: vec![],
        plan: vec![],
        visits: vec![],
        reviews: vec![],
        rejected: vec![],
    };
    while let Some(work) = fixture.session.execution.pending().first().cloned() {
        fixture
            .step(&work)
            .map_err(|e| format!("{}: {e}", work.invoke_id))?;
    }
    if fixture.session.execution.status() != Status::Done
        || fixture.visits != json!([1, 2, 2]).as_array().unwrap().as_slice()
        || fixture.decisions.len() != 7
        || fixture.reviews.len() != 2
        || fixture.reviews[0]["processes"] == fixture.reviews[1]["processes"]
        || fixture.rejected != ["red", "green"]
    {
        return Err("unexpected status, visits, checks or decisions".into());
    }
    let context = &fixture.session.execution.context()["context"];
    let approval: Value = serde_json::from_slice(
        &fixture
            .db
            .lock()
            .map_err(|_| "fixture database")?
            .read_artifact(
                project,
                fixture.journal.run_id(),
                context["approval"].as_str().ok_or("no receipt")?,
            )?,
    )?;
    if approval["revision"] != context["approved_revision"]
        || approval["versions"]["implementation"] != fixture.reviews[1]["implementation"]
    {
        return Err("approval did not bind latest implementation".into());
    }
    let retained = approval["ref"].as_str().ok_or("no retained revision")?;
    if !git(repo, &["remote"])?.is_empty()
        || !git(repo, &["status", "--porcelain"])?.is_empty()
        || fs::read_to_string(repo.join("label.sh"))? != INITIAL
        || git(repo, &["rev-parse", "feature"])? != git(repo, &["rev-parse", retained])?
        || git(repo, &["rev-parse", retained])? != approval["revision"]
        || git(repo, &["rev-list", "--count", "main..feature"])? != "7"
        || !git(repo, &["show", "feature:tests.sh"])?.contains("separator")
    {
        return Err("incorrect local revision or original checkout changed".into());
    }
    Ok(())
}

impl Fixture {
    fn step(&mut self, work: &Work) -> Check {
        if work.invoke_id == "slice_start" && self.visits.len() == 2 {
            self.restore(work)?;
            if work.input["artifact_versions"]["rework"].is_null() {
                return Err("missing active rework brief".into());
            }
        }
        let row = self.host.row(&work.id);
        let input = self.dir.join(format!("input-{row}"));
        let output = self.dir.join(format!("output-{row}"));
        fs::create_dir(&input)?;
        fs::create_dir(&output)?;
        let execution = &mut self.session.execution;
        let files = execution
            .descriptor(&work.id)?
            .artifacts(&work.input)?
            .unwrap_or_default();
        let mut names = vec![];
        for (name, spec) in &files.inputs {
            if let Some(bytes) = execution
                .read_input(&work.id, name)
                .map_err(|e| format!("{name}: {e}"))?
            {
                let path = if spec.path.is_empty() {
                    name
                } else {
                    &spec.path
                };
                fs::write(input.join(path), bytes)?;
                names.push(name.clone());
            }
        }
        execution.supplied_artifacts(&work.id, &names)?;
        self.journal.dispatch(
            &self.session,
            &self.host,
            &work.id,
            Destination::local(work)?,
            self.store.as_ref(),
            &[],
        )?;
        let pins = &work.input["artifact_versions"];
        for (name, approved) in [("ticket", &self.ticket), ("plan", &self.plan)] {
            if approved.len() == 2 && !pins[name].is_null() && pins[name] != approved[1] {
                return Err(format!("did not consume approved {name}").into());
            }
        }
        let mut result = json!({"exit_code":0,"status":"completed"});
        let mut reply = None;
        match work.src.as_str() {
            "bruk.agent" => reply = Some(self.agent(work, row, &input)?),
            "bruk.shell" => result = self.shell(work, &input, &output)?,
            "bruk.gate" => result = self.gate(work, &input)?,
            _ => return Err(format!("unexpected operation {}", work.input).into()),
        }
        let folder = Directory::open(&output)?;
        for (name, spec) in &files.outputs {
            let bytes = if spec.is_reply() {
                reply.take()
            } else {
                folder.read_optional(&spec.path, spec.max_bytes)?
            };
            if let Some(bytes) = bytes {
                spec.validate_bytes(&bytes)?;
                result["artifacts"][name] = json!(self.store.capture_artifact(Capture {
                    work: &work.id,
                    name,
                    media_type: &spec.media_type,
                    schema_version: spec.schema.as_ref().map(|x| x.version),
                    bytes: &bytes,
                    sensitive: false,
                    revision: None,
                    snapshot_sha256: None,
                })?);
            } else if spec.required {
                return Err(format!("missing output {name}").into());
            }
        }
        let event =
            self.session
                .execution
                .replay_result(work.id.clone(), Ok(result), self.store.as_ref());
        if let Event::Failed(_, reason) = &event {
            return Err(reason.to_string().into());
        }
        self.host.transition(&mut self.session, event)?;
        let phase = if self.session.execution.status() == Status::Done {
            Phase::Completed
        } else {
            Phase::Running
        };
        self.journal
            .commit(&self.session, &self.host, phase, self.store.as_ref(), &[])?;
        Ok(())
    }

    fn agent(&mut self, work: &Work, row: usize, input: &Path) -> Check<Vec<u8>> {
        if work.input["agent"] == "builtin/reviewer" {
            return Ok(br#"{"findings":[]}"#.to_vec());
        }
        let mut prompt = work.input["prompt"].as_str().ok_or("missing prompt")?;
        if work.input["conversation"] == true {
            let scope = self.session.execution.conversation_scope(&work.id)?;
            let turn = self
                .host
                .conversations
                .entry(row)
                .or_insert_with(|| Conversation {
                    identity: Identity {
                        provider: AgentProviderId::from_static("fixture"),
                        module: "fixture.offline".into(),
                        session: work.id.attempt.clone(),
                        access: "local".into(),
                        left_out: vec![],
                    },
                    scope,
                    round: 0,
                    state: State::Complete,
                    usage: Default::default(),
                    elapsed_ms: 0,
                });
            let state = std::mem::replace(&mut turn.state, State::Complete);
            if let State::Reply(feedback) = &state {
                prompt = feedback;
            }
            let reply = scripted_reply(
                work,
                input,
                &self.dir.join("work"),
                prompt,
                &self.session.execution.context()["context"]["phase"],
            )?;
            return Ok(serde_json::to_vec(&reply)?);
        }
        Err("expected conversational editor".into())
    }

    fn shell(&mut self, work: &Work, input: &Path, output: &Path) -> Check<Value> {
        let command = work.input["command"].as_str().ok_or("missing command")?;
        let mut process = isolated("/bin/sh", &self.dir.join("work"))
            .args(["-c", command])
            .env("BRUK_INPUT_DIR", input)
            .env("BRUK_OUTPUT_DIR", output)
            .env("BRUK_RUN_BRANCH", "feature");
        if let Some(vars) = work.input["env"].as_object() {
            for (key, value) in vars {
                process = process.env(key, value.as_str().ok_or("non-string environment value")?);
            }
        }
        if work.invoke_id == "slice_start" {
            self.visits
                .push(self.session.execution.context()["context"]["slice"].clone());
        }
        let result = process.run()?;
        if result.status.code() == Some(65) && work.invoke_id == "verify" {
            let evidence: Vec<Value> =
                serde_json::from_slice(&fs::read(output.join("processes.json"))?)?;
            let failed = evidence.last().ok_or("no failed command")?;
            if failed["check"] != "build" || failed["exit_code"] == 0 || failed["stderr"] == "" {
                return Err(format!("unexpected rejection: {}", result.stderr_text()).into());
            }
            let phase = self.session.execution.context()["context"]["phase"]
                .as_str()
                .ok_or("phase")?
                .to_owned();
            self.rejected.push(phase);
            return Ok(
                json!({"exit_code":65,"status":"completed","stdout":"","stderr":result.stderr_text().trim_end()}),
            );
        }
        if !result.success() {
            return Err(result.stderr_text().to_string().into());
        }
        Ok(
            json!({"exit_code":0,"status":"completed","stdout":result.stdout_text().trim_end(),"stderr":""}),
        )
    }

    fn gate(&mut self, work: &Work, input: &Path) -> Check<Value> {
        let id = work.gate_id().ok_or("missing gate identity")?;
        let pins = &work.input["artifact_versions"];
        let approve = GateAnswer::Approve { note: None };
        let answer = match work.invoke_id.as_str() {
            "preparation" => approve,
            "ticket_approval" | "plan_approval" => {
                let (versions, name, note) = if work.invoke_id == "ticket_approval" {
                    (&mut self.ticket, "ticket", "Name the CLI")
                } else {
                    (&mut self.plan, "plan", "Use a pure function")
                };
                versions.push(pins[name].clone());
                match versions.len() {
                    1 => GateAnswer::RequestChanges {
                        note: Some(note.into()),
                    },
                    2 if versions[0] != versions[1] => approve,
                    _ => return Err("wrong revision count".into()),
                }
            }
            "implementation_review" => {
                let summary = fs::read_to_string(input.join("summary"))?;
                if !summary.contains(DIAGNOSTIC) {
                    return Err(format!("missing GREEN edit in review: {summary}").into());
                }
                self.reviews.push(pins.clone());
                if self.reviews.len() == 1 {
                    GateAnswer::Choice {
                        id: "back_to_red".into(),
                        note: Some("Cover repeated spaces between words".into()),
                    }
                } else {
                    // Pause while the gate is waiting for the operator. The
                    // runner cannot resume with an operation still issued.
                    self.journal.undispatched(&work.id);
                    self.journal.commit(
                        &self.session,
                        &self.host,
                        Phase::Paused,
                        self.store.as_ref(),
                        &[],
                    )?;
                    self.restore(work)?;
                    self.journal.commit(
                        &self.session,
                        &self.host,
                        Phase::Running,
                        self.store.as_ref(),
                        &[],
                    )?;
                    self.journal.dispatch(
                        &self.session,
                        &self.host,
                        &work.id,
                        Destination::local(work)?,
                        self.store.as_ref(),
                        &[],
                    )?;
                    self.reject_missing(work)?;
                    GateAnswer::Choice {
                        id: "approve".into(),
                        note: None,
                    }
                }
            }
            _ => return Err("unexpected review".into()),
        };
        if !self.store.verify_review(&work.id) {
            return Err("cannot verify review".into());
        }
        let Event::Completed(_, value) = work.answer_gate(&id, &answer, &[])? else {
            return Err("invalid gate response".into());
        };
        if !self.decisions.insert(id) {
            return Err("decision replayed".into());
        }
        Ok(value)
    }

    fn restore(&mut self, work: &Work) -> Check {
        self.journal = self
            .db
            .lock()
            .map_err(|_| "fixture database")?
            .workflow_journal(self.project, &work.id.run_id)?
            .ok_or("no saved workflow")?;
        self.journal.verify()?;
        if !matches!(self.journal.phase(), Phase::Running | Phase::Paused)
            || !self.journal.issued().is_empty()
        {
            return Err("workflow cannot resume without recovery".into());
        }
        let restored = self.journal.checkpoint();
        self.host = restored.host().clone();
        self.session = restored.restore(&WorkflowRegistry::default())?;
        self.session
            .execution
            .bind_artifact_store(self.store.clone());
        if self.session.execution.pending() != std::slice::from_ref(work) {
            return Err("changed pending work after restore".into());
        }
        Ok(())
    }

    fn reject_missing(&self, work: &Work) -> Check {
        let file = self.artifacts.join(
            work.input["artifact_versions"]["implementation"]
                .as_str()
                .ok_or("missing approval input")?,
        );
        let backup = self.dir.join("missing");
        fs::rename(&file, &backup)?;
        let rejected = !self.store.verify_review(&work.id);
        fs::rename(&backup, &file)?;
        if !rejected {
            return Err("missing evidence was accepted".into());
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn complete_offline_feature() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("project");
    fixture(&repo, "self-host", super::FLOW).unwrap();
    let db = ProjectDatabase::open(root.join("bruk.db")).unwrap();
    let project = db.register_project("fixture", &repo, "main", "").unwrap();
    run(&root, &repo, db, project.id).unwrap();
}
