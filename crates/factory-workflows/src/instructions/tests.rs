use std::{fs, path::Path};

use factory_types::{AgentProviderId, ProjectSandboxMode};
use tempfile::TempDir;

use super::*;
use crate::definitions::{AgentTaskStepDef, BRUK_CONFIG_DIR, DefinitionStamp, DiagnosticSeverity};
use crate::step_context::{
    StepContextBundle, StepContextError, StepMcpScope, compile_step_context,
};

fn project(files: &[(&str, &str)]) -> TempDir {
    let temp = TempDir::new().unwrap();
    for (name, text) in files {
        write(temp.path(), name, text);
    }
    temp
}

/// `agents/…` and `skills/…` are Bruk's; anything else is the project's own file.
fn write(root: &Path, name: &str, text: &str) {
    let path = if name.starts_with("agents/") || name.starts_with("skills/") {
        root.join(BRUK_CONFIG_DIR).join(name)
    } else {
        root.join(name)
    };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// What a step on `agent` gets. A chat compiles its turns the same way, from a step of its own.
fn step(
    catalog: &BrukCatalog,
    agent: &str,
    skills: &[&str],
) -> Result<StepContextBundle, StepContextError> {
    let provider = AgentProviderId::from_static("claude");
    let step = AgentTaskStepDef {
        id: "work".into(),
        name: "Work".into(),
        agent: Some(agent.into()),
        provider: None,
        model: None,
        skills: skills.iter().map(|id| (*id).into()).collect(),
        prompt: "The step's own prompt.".into(),
        inputs: Default::default(),
        outputs: Vec::new(),
        mcp: Vec::new(),
    };
    compile_step_context(
        catalog,
        &step,
        provider,
        ProjectSandboxMode::WorkspaceWrite,
        None,
        StepMcpScope::none(),
    )
}

fn preview(catalog: &BrukCatalog, agent: &str) -> Assembled {
    catalog
        .preview_agent(catalog.raw_agent(agent).unwrap())
        .assembled
}

/// Each part's source, in a word, and its text.
fn parts(instructions: &Instructions) -> Vec<(String, &str)> {
    instructions
        .parts()
        .iter()
        .map(|part| {
            let source = match &part.source {
                InstructionSource::Agent { canonical_id, .. } => canonical_id.clone(),
                InstructionSource::File { path, agent } => format!("{path} by {agent}"),
                InstructionSource::Skill { canonical_id, .. } => canonical_id.clone(),
                InstructionSource::RepositorySkills => "repository".into(),
            };
            (source, &instructions.text()[part.body.clone()])
        })
        .collect()
}

fn family() -> TempDir {
    project(&[
        (
            "agents/root.md",
            "---\nskills: [style, project/style]\ninclude_files: [docs/base.md, docs/both.md]\n---\n\n  Root rules.  \n\n",
        ),
        // A base with nothing to say.
        ("agents/quiet.md", "---\nextends: root\n---\n\n \n"),
        (
            "agents/implementer.md",
            "---\nextends: quiet\nskills: [style, blank, minimal-diffs]\ninclude_files: [./docs//both.md, docs/child.md]\n---\nSee [the guide](docs/linked.md) and `docs/code.md`.\n",
        ),
        (
            "skills/style.md",
            "---\nname: House style\n---\n\n# Style\n\nBe brief. 🇳🇴\n",
        ),
        ("skills/blank.md", "---\nname: Blank\n---\n"),
        ("docs/base.md", "Base file.\n"),
        ("docs/both.md", "Shared file.\n"),
        ("docs/child.md", "Child file: é.\n"),
        ("docs/linked.md", "Never read."),
        ("docs/code.md", "Never read."),
    ])
}

#[test]
fn a_preview_is_exactly_what_a_session_gets_and_says_where_each_part_is_from() {
    let temp = family();
    let catalog = BrukCatalog::load_for_project(temp.path());
    let assembled = preview(&catalog, "implementer");
    let bundle = step(&catalog, "implementer", &[]).unwrap();
    assert_eq!(assembled.instructions.text(), bundle.system_instructions);
    assert_eq!(assembled.skill_ids, bundle.included_skill_ids);
    assert_eq!(assembled.problems, []);
    let minimal = catalog.resolve_skill("builtin/minimal-diffs").unwrap();
    assert_eq!(
        parts(&assembled.instructions),
        [
            ("project/root".to_owned(), "Root rules."),
            (
                "project/implementer".to_owned(),
                "See [the guide](docs/linked.md) and `docs/code.md`."
            ),
            ("docs/base.md by project/root".to_owned(), "Base file."),
            ("docs/both.md by project/root".to_owned(), "Shared file."),
            (
                "docs/child.md by project/implementer".to_owned(),
                "Child file: é."
            ),
            ("project/style".to_owned(), "# Style\n\nBe brief. 🇳🇴"),
            (
                "builtin/minimal-diffs".to_owned(),
                minimal.instructions.trim()
            ),
        ]
    );
    let text = assembled.instructions.text();
    assert!(
        text.contains("\n\n## File: docs/child.md\n\nChild file: é.\n\n## Skill: House style\n\n")
    );
    assert_eq!(text.matches("Be brief.").count(), 1);
    assert!(!text.contains("Never read."));
    // Found, and nothing in it: said, not hidden.
    assert_eq!(
        assembled.empty,
        [InstructionSource::Skill {
            canonical_id: "project/blank".into(),
            name: "Blank".into()
        }]
    );

    // The step's own prompt and skills are the step's.
    let with_skill = step(&catalog, "implementer", &["test-verification"]).unwrap();
    assert!(with_skill.system_instructions.starts_with(text));
    assert!(with_skill.system_instructions.len() > text.len());
    assert!(!with_skill.system_instructions.contains("own prompt"));
}

#[test]
fn the_parts_cover_the_text_without_a_gap() {
    let temp = family();
    let catalog = BrukCatalog::load_for_project(temp.path());
    let mut instructions = preview(&catalog, "implementer").instructions;
    assert!(instructions.push(
        InstructionSource::RepositorySkills,
        None,
        "## Repository skills\n\n- One"
    ));
    assert!(!instructions.push(InstructionSource::RepositorySkills, Some("Nothing"), " \n"));
    let mut at = 0;
    for (index, part) in instructions.parts().iter().enumerate() {
        assert_eq!(part.range.start, at);
        assert!(part.body.start >= at && part.body.end == part.range.end);
        assert_eq!(instructions.part_at(at), Some(index));
        at = part.range.end;
        assert_eq!(instructions.part_at(at - 1), Some(index));
    }
    assert_eq!(at, instructions.text().len());
    assert_eq!(instructions.part_at(at), None);
    assert_eq!(Instructions::default().part_at(0), None);
}

#[test]
fn a_subagent_gets_its_files_in_its_own_session_only() {
    let temp = family();
    write(
        temp.path(),
        "agents/lead.md",
        "---\nsubagents: [implementer]\n---\nLead.\n",
    );
    let catalog = BrukCatalog::load_for_project(temp.path());
    let bundle = step(&catalog, "lead", &[]).unwrap();
    assert_eq!(bundle.system_instructions, "Lead.");
    assert_eq!(
        bundle.subagents[0].prompt,
        preview(&catalog, "implementer").instructions.text()
    );
    assert_eq!(preview(&catalog, "lead").instructions.text(), "Lead.");
}

#[test]
fn what_is_missing_stops_a_session_and_leaves_a_partial_preview_that_says_so() {
    let temp = project(&[
        (
            "agents/a.md",
            "---\nskills: [gone, style]\ninclude_files: [gone.md, here.md]\n---\nText.\n",
        ),
        ("agents/lead.md", "---\nsubagents: [a]\n---\nLead.\n"),
        ("skills/style.md", "Brief.\n"),
        ("here.md", "Here."),
    ]);
    let catalog = BrukCatalog::load_for_project(temp.path());
    let assembled = preview(&catalog, "a");
    assert_eq!(
        assembled.instructions.text(),
        "Text.\n\n## File: here.md\n\nHere.\n\n## Skill: Style\n\nBrief."
    );
    let gone_file = InstructionProblem::File {
        path: "gone.md".into(),
        agent: "project/a".into(),
        error: IncludedFileError::Missing,
    };
    assert_eq!(
        assembled.problems,
        [
            gone_file.clone(),
            InstructionProblem::UnknownSkill("gone".into())
        ]
    );
    for agent in ["a", "lead"] {
        let error = step(&catalog, agent, &[]).unwrap_err();
        assert!(
            matches!(&error, StepContextError::IncludedFile { path, .. } if path == "gone.md"),
            "{error:?}"
        );
        assert!(error.to_string().contains("project/a"), "{error}");
    }
    let reported = catalog.validate();
    assert!(
        reported.iter().any(|d| d.subject == "project/a"
            && d.severity == DiagnosticSeverity::Error
            && d.message == gone_file.to_string()),
        "{reported:?}"
    );
}

#[test]
fn a_broken_chain_keeps_the_part_that_resolves() {
    let temp = project(&[
        ("agents/orphan.md", "---\nextends: gone\n---\nOrphan.\n"),
        ("agents/child.md", "---\nextends: orphan\n---\nChild.\n"),
        ("agents/one.md", "---\nextends: two\n---\nOne.\n"),
        ("agents/two.md", "---\nextends: one\n---\nTwo.\n"),
    ]);
    let catalog = BrukCatalog::load_for_project(temp.path());
    let assembled = preview(&catalog, "child");
    assert_eq!(assembled.instructions.text(), "Orphan.\n\nChild.");
    assert_eq!(
        assembled.problems,
        [InstructionProblem::Base(ExtendsError::NotFound {
            agent: "project/orphan".into(),
            base: "gone".into()
        })]
    );
    let assembled = preview(&catalog, "one");
    assert_eq!(assembled.instructions.text(), "Two.\n\nOne.");
    assert!(
        matches!(&assembled.problems[..], [InstructionProblem::Base(ExtendsError::Cycle(chain))]
            if chain == "project/one -> project/two -> project/one")
    );
    assert!(step(&catalog, "one", &[]).is_err());
}

#[test]
fn an_agent_can_include_only_so_many_files() {
    let list = |range: Range<usize>| range.map(|n| format!("  - f{n}.md\n")).collect::<String>();
    let temp = project(&[
        (
            "agents/base.md",
            &format!("---\ninclude_files:\n{}---\n", list(0..20)),
        ),
        (
            "agents/child.md",
            &format!("---\nextends: base\ninclude_files:\n{}---\n", list(20..33)),
        ),
    ]);
    for n in 0..33 {
        write(temp.path(), &format!("f{n}.md"), "x");
    }
    let catalog = BrukCatalog::load_for_project(temp.path());
    let assembled = preview(&catalog, "child");
    assert_eq!(assembled.instructions.parts().len(), MAX_INCLUDED_FILES);
    assert_eq!(
        assembled.problems,
        [InstructionProblem::File {
            path: "f32.md".into(),
            agent: "project/child".into(),
            error: IncludedFileError::TooMany
        }]
    );
    assert!(step(&catalog, "child", &[]).is_err());
}

#[test]
fn a_changed_file_changes_the_stamp_and_the_reviewed_definition_but_not_a_loaded_catalog() {
    let temp = project(&[
        (
            "agents/a.md",
            "---\ninclude_files: [docs/rules.md]\ntools:\n  allow: [mcp__web__fetch]\n---\nText.\n",
        ),
        (
            "agents/plain.md",
            "---\ntools:\n  allow: [mcp__web__fetch]\n---\nText.\n",
        ),
        ("docs/rules.md", "First."),
    ]);
    let load = || BrukCatalog::load_for_project(temp.path());
    let reviewed = |catalog: &BrukCatalog, id: &str| {
        let agent = catalog.resolve_agent(id).unwrap();
        (
            catalog.chat_mcp_agent(&agent).unwrap().definition,
            crate::events::agent_sha256(catalog, &agent).unwrap(),
        )
    };
    let first = load();
    let stamp = |catalog: &BrukCatalog| {
        DefinitionStamp::read(temp.path()).including(temp.path(), catalog.included_files.paths())
    };
    assert_eq!(stamp(&first), first.definition_stamp);

    write(temp.path(), "docs/rules.md", "Second, longer.");
    assert_ne!(stamp(&first), first.definition_stamp);
    let second = load();
    assert_eq!(stamp(&second), second.definition_stamp);
    let (before, after) = (reviewed(&first, "a"), reviewed(&second, "a"));
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
    assert_eq!(reviewed(&first, "plain"), reviewed(&second, "plain"));

    // A run holds the catalog it started with, so its text stays.
    let text = |catalog: &BrukCatalog| step(catalog, "a", &[]).unwrap().system_instructions;
    assert!(text(&first).ends_with("First."));
    assert!(text(&second).ends_with("Second, longer."));
    // An editor's preview reads the file as it is.
    assert!(
        preview(&first, "a")
            .instructions
            .text()
            .ends_with("Second, longer.")
    );

    // Without its text there's nothing to have reviewed.
    fs::remove_file(temp.path().join("docs/rules.md")).unwrap();
    let gone = load();
    let agent = gone.resolve_agent("a").unwrap();
    assert!(gone.chat_mcp_agent(&agent).is_none());
}
