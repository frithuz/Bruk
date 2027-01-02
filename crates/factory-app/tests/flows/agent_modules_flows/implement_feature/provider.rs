//! Substitute the provider at the normal module boundary. The chart
//! receives real messages, tool events and private artifact replies.
use super::*;
use factory_module_api::agent::FileDiff;

pub(super) const PRIVATE: &str = "internal reviewer evidence for the offline fixture";
pub(super) const CHILD: &str = "Inspect label samples";
pub(super) const DIAGNOSTIC: &str = "One label is missing a separator";
pub(super) const MESSAGE: &str = "I fixed spacing around abbreviations.";
pub(super) const REVIEWERS: [&str; 4] =
    ["correctness", "integration", "security_data", "operations"];

fn input(turn: &Turn<'_>, name: &str) -> Value {
    let state = turn.fake.state();
    let session = state
        .sessions
        .iter()
        .find(|s| s.id == turn.session)
        .unwrap();
    let path = session
        .additional_dirs
        .iter()
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
        .unwrap_or_else(|| panic!("missing {name}"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn report(turn: &Turn<'_>, reviewer: Option<&str>, hold: bool) -> Value {
    let revision = input(turn, "revision.json");
    let base = revision["base"].as_str().unwrap();
    let head = revision["head"].as_str().unwrap();
    assert!(turn.text.contains(base));
    let mut checks = json!({});
    for key in [
        "behavioral_complexity",
        "blast_radius",
        "containment_recovery",
        "detectability",
        "potential_damage",
        "verification_evidence",
    ] {
        let blocked =
            hold && key == "verification_evidence" && reviewer.is_none_or(|r| r == "correctness");
        checks[key] = json!({
            "rating":if blocked {"HOLD"}else{"CLEAR"},"evidence":PRIVATE,"rationale":"Both hunks reviewed.",
            "conclusion":if blocked {"Fix the abbreviated label."}else{"Covered by the checks."},
            "limited_and_reversible":true,"failure_paths_verified":true,"monitoring_ready":true,
            "containment_ready":true,"repair_ready":true,
        });
    }
    if let Some(id) = reviewer {
        json!({"base":base,"head":head,"reviewer":id,"checks":checks,
            "release":{"mode":"gated","evidence":PRIVATE}})
    } else {
        let lanes = input(turn, "reviews.json");
        for lane in REVIEWERS {
            assert_eq!(lanes[lane]["reviewer"], lane);
            assert_eq!(lanes[lane]["head"], head);
        }
        let verdict = if hold { "HOLD" } else { "READY" };
        json!({"base":base,"head":head,"merge":verdict,"summary":"The label checks ran.",
            "checks":checks,"findings":[],"report":format!("**Merge — {verdict}**\nLabel verification")})
    }
}

fn rewrite(turn: &Turn<'_>, prefix: &str) {
    let path = turn.working_dir.join("labels.txt");
    let old = fs::read_to_string(&path).unwrap();
    let new = checkout::contents(prefix);
    fs::write(path, &new).unwrap();
    let mut call =
        ToolCall::new("edit", "labels.txt", ToolKind::Edit).with_status(ToolCallStatus::Completed);
    call.diffs
        .push(FileDiff::new("labels.txt", new).with_old_text(old));
    turn.emit(AgentEvent::ToolCallStarted(call));
}

fn child(turn: &Turn<'_>) {
    turn.emit(AgentEvent::ToolCallStarted(
        ToolCall::new("sample", CHILD, ToolKind::Read).with_status(ToolCallStatus::InProgress),
    ));
    let mut output = String::from("first sample\n");
    for n in 0..4096 {
        if n == 2048 {
            output.push_str("middle sample\n");
        }
        output.push_str(&"a".repeat(540));
        output.push('\n');
    }
    output.push_str("last sample\n");
    turn.emit(AgentEvent::ToolCallUpdated(
        ToolCallUpdate::new("sample")
            .with_output_text(output)
            .with_status(ToolCallStatus::Completed),
    ));
    turn.reply("I found an abbreviated label.");
}

fn record(root: &Path, phase: &str) {
    let mut out = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("turns"))
        .unwrap();
    out.write_all(format!("{phase}\n").as_bytes()).unwrap();
}

pub(super) fn install(fake: &Fake, dir: &Path) {
    let root = dir.to_owned();
    fake.script(move |turn| respond(&root, turn));
}

fn respond(root: &Path, turn: &Turn<'_>) -> PromptOutcome {
    let text = turn.text.trim();
    let issue = root.join("issue");
    let ready = root.join("fixed").exists();
    let phase = |name: &str| record(root, name);
    if text.starts_with("Fetch the latest version of LOCAL-71") {
        phase("challenge");
        if issue.exists() {
            assert_eq!(
                fs::read_to_string(issue).unwrap(),
                "Trim padding and keep tabs"
            );
            turn.reply("The issue includes both cases.\nREADY");
        } else {
            let response = turn.bruk().call(
                "ask_questions",
                json!({"questions":[
                    {"question":"Trim padding?","options":["Trim","Keep"]},
                    {"question":"How should tabs be handled?"}
                ]}),
            );
            assert!(response.contains("recorded"), "{response}");
            turn.reply("Waiting for two decisions.");
        }
    } else if text.contains("Keep tabs") && !issue.exists() && !text.starts_with("Refine only") {
        phase("answers");
        assert!(text.contains("Trim"));
        turn.reply(
            "Two decisions made.\nQ. Trim padding?\nA. Trim\nQ. Tabs?\nA. Keep tabs\nREFINE",
        );
    } else if text.starts_with("Refine only LOCAL-71") {
        phase("refine");
        assert!(text.contains("A. Keep tabs"));
        fs::write(issue, "Trim padding and keep tabs").unwrap();
        turn.reply("Both decisions saved.\nREADY");
    } else if text.starts_with("Fetch LOCAL-71 from Planner. Write") {
        phase("red");
        turn.emit(AgentEvent::Warning {
            message: DIAGNOSTIC.into(),
        });
        fs::write(turn.working_dir.join("tests.txt"), "trim and tabs\n").unwrap();
        turn.reply("Repeated whitespace failed.\nFOCUSED FAIL\nRED");
    } else if text.starts_with("Implement LOCAL-71") {
        if text.contains("Workspace verification exited 100") {
            phase("repair");
            assert!(text.contains("Verify repeated whitespace"));
            turn.hold();
            rewrite(turn, "repaired");
            turn.reply("I fixed repeated whitespace.\nFOCUSED PASS\nGREEN");
        } else {
            phase("green");
            let mut bruk = turn.bruk();
            let id = bruk.delegate("Read the samples.");
            assert!(!id.is_empty());
            assert!(bruk.wait(&[&id]).contains("abbreviated label"));
            rewrite(turn, "first");
            turn.reply("The focused test passes.\nFOCUSED PASS\nGREEN");
        }
    } else if text == "Read the samples." {
        phase("helper");
        child(turn);
    } else if text.starts_with("Review Green's implementation") {
        phase("refactor");
        turn.reply("No further edits.\nREVIEW COMPLETE\nUNCHANGED");
    } else if let Some(id) = text
        .strip_prefix("Your reviewer ID is ")
        .and_then(|s| s.split_once('.').map(|p| p.0))
    {
        assert!(REVIEWERS.contains(&id));
        phase(id);
        turn.reply(&report(turn, Some(id), !ready).to_string());
    } else if text.starts_with("Synthesize the four reviews") {
        phase("assess");
        turn.reply(&report(turn, None, !ready).to_string());
    } else if text.starts_with("Resolve the current mergeability findings") {
        phase("fix");
        assert_eq!(input(turn, "results.json")["merge"], "HOLD");
        turn.hold();
        rewrite(turn, "reviewed");
        fs::write(root.join("fixed"), "fixed").unwrap();
        turn.reply(&format!("{MESSAGE}\nFOCUSED PASS\nFIXED"));
    } else if text.starts_with("Review the tested changes for LOCAL-71") {
        phase("prepare request");
        assert!(text.contains("**Merge — READY**"));
        turn.reply(concat!(
            "OPEN_PR\nlabels.txt\ntests.txt\n\nNormalize labels\n\n",
            "Trim padding and keep tabs.\n\nVersion-Bump: Major\n",
            "Changelog: Normalize labels\nFixes: LOCAL-71",
        ));
    } else {
        phase("unexpected");
        panic!(
            "unexpected provider prompt: {}",
            text.chars().take(100).collect::<String>()
        );
    }
    done()
}
