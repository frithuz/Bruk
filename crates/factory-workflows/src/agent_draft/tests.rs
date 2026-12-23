use std::fs;

use tempfile::TempDir;

use super::*;

struct Project {
    temp: TempDir,
}

impl Project {
    fn new(agents: &[(&str, &str)]) -> Self {
        let project = Self {
            temp: TempDir::new().unwrap(),
        };
        for (name, source) in agents {
            project.write(&format!("agents/{name}.md"), source);
        }
        project
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root().join(BRUK_CONFIG_DIR).join(name)
    }

    fn write(&self, name: &str, source: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    fn catalog(&self) -> BrukCatalog {
        BrukCatalog::load_for_project(self.root())
    }

    fn open(&self, id: &str) -> AgentDraft {
        let catalog = self.catalog();
        AgentDraft::open(self.root(), catalog.raw_agent(id).unwrap()).unwrap()
    }

    fn create(&self, id: &str) -> AgentDraft {
        let mut draft = AgentDraft::new(self.root(), None);
        draft.agent.id = id.to_owned();
        draft
    }
}

/// The severity and message of each problem with `field`.
fn problems_of(
    draft: &AgentDraft,
    catalog: &BrukCatalog,
    field: AgentField,
) -> Vec<(DiagnosticSeverity, String)> {
    let files = catalog.preview_agent(&draft.agent).assembled.problems;
    draft
        .check(catalog, &files)
        .into_iter()
        .filter(|problem| problem.field == field)
        .map(|problem| (problem.severity, problem.message))
        .collect()
}

fn blocked_fields(result: Result<AgentDraft, SaveAgentError>) -> Vec<AgentField> {
    match result {
        Err(SaveAgentError::Blocked(problems)) => {
            problems.into_iter().map(|problem| problem.field).collect()
        }
        other => panic!("expected the save to be blocked, got {other:?}"),
    }
}

const AUDITOR: &str = "\
# Kept by hand.
id: security-auditor # not the file's name
name: Auditor
color: red # another tool's
extends: builtin/reviewer
include_repo_instructions: false
skills:
  - minimal-diffs # always
  - gone-skill
tools:
  deny: [Write]
  modes: [plan]
";

fn auditor() -> String {
    format!("---\n{AUDITOR}---\n\nAudit it.\n\n---\n\nThen stop.\n")
}

#[test]
fn a_new_agent_is_written_under_its_id_and_reads_back_the_same() {
    let project = Project::new(&[]);
    let mut draft = project.create("docs-writer");
    draft.agent.name = " Docs writer ".into();
    draft.agent.extends = Some("builtin/implementer".into());
    draft.agent.include_repo_instructions = Some(false);
    draft.agent.provider = Some("not-installed".parse().unwrap());
    draft.agent.instructions = "Write docs.\n\n---\n\nWith care: # always\n".into();
    assert!(draft.is_new() && draft.has_edits());
    assert!(
        !project.path("agents").exists(),
        "nothing is written before the save"
    );

    let saved = draft.save(&project.catalog()).unwrap();
    assert!(!saved.is_new() && !saved.has_edits());
    assert_eq!(saved.shown_path(), ".agents/bruk/agents/docs-writer.md");
    let catalog = project.catalog();
    let agent = catalog.raw_agent("project/docs-writer").unwrap();
    assert_eq!(*agent, saved.agent);
    assert_eq!(agent.name, "Docs writer");
    assert_eq!(agent.include_repo_instructions, Some(false));
    assert_eq!(agent.model, None);
    assert_eq!(
        agent.instructions,
        "Write docs.\n\n---\n\nWith care: # always"
    );
}

#[test]
fn an_edit_changes_only_its_own_field_in_the_file_it_came_from() {
    let project = Project::new(&[("auditor", &auditor())]);
    let mut draft = project.open("security-auditor");
    assert_eq!(draft.unknown_keys(), ["color", "tools.modes"]);
    let unchanged = draft.save(&project.catalog()).unwrap();
    assert_eq!(project.read("agents/auditor.md"), auditor());
    assert_eq!(unchanged, draft);

    draft.agent.model = Some("opus".into());
    let mut draft = draft.save(&project.catalog()).unwrap();
    assert_eq!(
        project.read("agents/auditor.md"),
        auditor().replace(AUDITOR, &format!("{AUDITOR}model: opus\n"))
    );
    assert!(!project.path("agents/security-auditor.md").exists());

    // Back to unset, with a list changed in place and the text rewritten.
    draft.agent.model = None;
    draft.agent.skills = vec!["minimal-diffs".into(), "test-verification".into()];
    draft.agent.tools.deny.clear();
    draft.agent.instructions = "Audit all of it.".into();
    draft.save(&project.catalog()).unwrap();
    let expected = AUDITOR
        .replace("  - gone-skill\n", "  - test-verification\n")
        .replace("  deny: [Write]\n", "");
    assert_eq!(
        project.read("agents/auditor.md"),
        format!("---\n{expected}---\n\nAudit all of it.\n")
    );
    let catalog = project.catalog();
    let agent = catalog.raw_agent("security-auditor").unwrap();
    assert_eq!(agent.include_repo_instructions, Some(false));
    assert_eq!(agent.extends.as_deref(), Some("builtin/reviewer"));
}

#[test]
fn each_way_of_writing_a_file_survives_an_edit() {
    for (before, after) in [
        // No frontmatter, and none closed yet.
        ("Just text.\n", "---\nmodel: opus\n---\n\nJust text.\n"),
        ("", "---\nmodel: opus\n---\n\n"),
        ("---\n---\nText.", "---\nmodel: opus\n---\nText."),
        (
            "---\n# only a note\n---\nText.",
            "---\n# only a note\nmodel: opus\n---\nText.",
        ),
        (
            "\u{feff}---\r\nname: Windows\r\n---\r\nText.\r\n",
            "\u{feff}---\r\nname: Windows\r\nmodel: opus\r\n---\r\nText.\r\n",
        ),
        (
            "---\nmodel: 'sonnet' # fast\nname: A\n---\n",
            "---\nmodel: 'opus' # fast\nname: A\n---\n",
        ),
        (
            "---\nmodel:\nname: A\n---\n",
            "---\nmodel: opus\nname: A\n---\n",
        ),
    ] {
        let project = Project::new(&[("a", before)]);
        let mut draft = project.open("a");
        draft.agent.model = Some("opus".into());
        let mut saved = draft.save(&project.catalog()).unwrap();
        assert_eq!(project.read("agents/a.md"), after, "{before:?}");
        // And back.
        saved.agent.model = None;
        saved.save(&project.catalog()).unwrap();
        assert_eq!(project.catalog().raw_agent("a").unwrap().model, None);
    }

    let project = Project::new(&[("a", "---\r\nname: A\r\n---\r\n\r\nOne.\r\nTwo.\r\n")]);
    let mut draft = project.open("a");
    draft.agent.instructions = "One.\nThree.".into();
    let mut draft = draft.save(&project.catalog()).unwrap();
    assert_eq!(
        project.read("agents/a.md"),
        "---\r\nname: A\r\n---\r\n\r\nOne.\r\nThree.\r\n"
    );
    draft.agent.instructions.clear();
    let mut draft = draft.save(&project.catalog()).unwrap();
    assert_eq!(project.read("agents/a.md"), "---\r\nname: A\r\n---\r\n");
    draft.agent.instructions = "Back.".into();
    draft.save(&project.catalog()).unwrap();
    assert_eq!(
        project.read("agents/a.md"),
        "---\r\nname: A\r\n---\r\n\r\nBack.\r\n"
    );
}

#[test]
fn yaml_that_cant_be_edited_in_place_is_left_alone() {
    let source = "---\nname: &who Shared\ndescription: *who\n---\nText.\n";
    let project = Project::new(&[("a", source)]);
    let mut draft = project.open("a");
    draft.agent.instructions = "Only the text.".into();
    let mut draft = draft.save(&project.catalog()).unwrap();
    let source = project.read("agents/a.md");
    assert!(source.contains("*who") && source.contains("Only the text."));

    draft.agent.name = "Other".into();
    let result = draft.save(&project.catalog());
    assert!(
        matches!(result, Err(SaveAgentError::CantPatch { .. })),
        "{result:?}"
    );
    assert_eq!(project.read("agents/a.md"), source);
}

#[test]
fn an_id_has_to_be_valid_and_free() {
    let project = Project::new(&[
        ("taken", "---\nid: writer\n---\nWrite.\n"),
        ("broken", "---\nsandbox: nope\n---\nText.\n"),
    ]);
    let catalog = project.catalog();
    for id in ["", "Docs Writer", "../escape", "writer", "broken"] {
        let result = project.create(id).save(&catalog);
        assert_eq!(blocked_fields(result), [AgentField::Id], "{id:?}");
    }
    // The file's name is taken by an agent with another ID, which only the disk knows.
    let result = project.create("taken").save(&catalog);
    assert!(
        matches!(result, Err(SaveAgentError::Exists(_))),
        "{result:?}"
    );
    assert_eq!(
        project.read("agents/taken.md"),
        "---\nid: writer\n---\nWrite.\n"
    );

    // Two drafts for one new ID: the second to save finds the first's file.
    let mut second = project.create("fresh");
    second.agent.instructions = "Second.".into();
    project.create("fresh").save(&catalog).unwrap();
    let result = second.save(&catalog);
    assert!(
        matches!(result, Err(SaveAgentError::Exists(_))),
        "{result:?}"
    );
    assert_eq!(second.agent.instructions, "Second.");
}

#[test]
fn an_agent_can_take_the_place_of_a_built_in_one_and_extend_it() {
    let project = Project::new(&[]);
    let mut draft = project.create("implementer");
    draft.agent.extends = Some("implementer".into());
    draft.agent.instructions = "Here, too.".into();
    let catalog = project.catalog();
    let [(severity, message)] = &problems_of(&draft, &catalog, AgentField::Id)[..] else {
        panic!("expected one notice");
    };
    assert_eq!(*severity, DiagnosticSeverity::Warning);
    assert!(message.contains("Built-in"), "{message}");

    draft.save(&catalog).unwrap();
    let resolved = project.catalog().resolve_agent("implementer").unwrap();
    assert_eq!(
        resolved.lineage,
        ["builtin/implementer", "project/implementer"]
    );
    assert!(resolved.instructions.ends_with("\n\nHere, too."));
}

#[test]
fn a_change_or_deletion_outside_is_never_overwritten() {
    let project = Project::new(&[("a", "---\nname: A\nmodel: opus\n---\nText.\n")]);
    let mut draft = project.open("a");
    draft.agent.description = "Mine".into();
    assert_eq!(draft.disk_state(), DiskState::Same);

    let theirs = "---\nname: Theirs\n---\nTheir text.\n";
    project.write("agents/a.md", theirs);
    assert_eq!(draft.disk_state(), DiskState::Changed);
    let before = draft.clone();
    let result = draft.save(&project.catalog());
    assert!(
        matches!(result, Err(SaveAgentError::Changed(_))),
        "{result:?}"
    );
    assert_eq!(project.read("agents/a.md"), theirs);
    assert_eq!(draft, before);

    // Keeping the edits puts them on top of what's there now.
    let draft = draft.onto_disk().unwrap();
    assert_eq!(draft.agent.name, "Theirs");
    assert_eq!(draft.agent.description, "Mine");
    assert_eq!(draft.agent.model, None);
    let draft = draft.save(&project.catalog()).unwrap();
    assert_eq!(
        project.read("agents/a.md"),
        "---\nname: Theirs\ndescription: Mine\n---\nTheir text.\n"
    );

    fs::remove_file(project.path("agents/a.md")).unwrap();
    assert_eq!(draft.disk_state(), DiskState::Deleted);
    let mut draft = draft;
    draft.agent.model = Some("opus".into());
    let result = draft.save(&project.catalog());
    assert!(
        matches!(result, Err(SaveAgentError::Deleted(_))),
        "{result:?}"
    );
    assert!(!project.path("agents/a.md").exists());
    let draft = draft.onto_disk().unwrap();
    assert!(draft.is_new());
    draft.save(&project.catalog()).unwrap();
    assert!(project.read("agents/a.md").contains("model: opus"));
}

#[cfg(unix)]
#[test]
fn a_save_never_leaves_the_project() {
    use std::os::unix::fs::symlink;
    let elsewhere = TempDir::new().unwrap();
    let outside = elsewhere.path().join("shared.md");
    fs::write(&outside, "Shared.\n").unwrap();

    let project = Project::new(&[("a", "Text.\n")]);
    symlink(&outside, project.path("agents/linked.md")).unwrap();
    symlink("a.md", project.path("agents/inside.md")).unwrap();
    let mut draft = project.open("linked");
    draft.agent.instructions = "Mine.".into();
    let result = draft.save(&project.catalog());
    assert!(
        matches!(result, Err(SaveAgentError::OutsideProject(_))),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), "Shared.\n");

    // A link that stays inside keeps being one.
    let mut draft = project.open("inside");
    draft.agent.instructions = "Through the link.".into();
    draft.save(&project.catalog()).unwrap();
    assert_eq!(project.read("agents/a.md"), "Through the link.\n");
    assert!(project.path("agents/inside.md").is_symlink());

    // The canonical root, so that only the check on the folder can stop it.
    let project = TempDir::new().unwrap();
    let root = fs::canonicalize(project.path()).unwrap();
    fs::create_dir_all(root.join(".agents/bruk")).unwrap();
    symlink(elsewhere.path(), root.join(".agents/bruk/agents")).unwrap();
    let mut draft = AgentDraft::new(&root, None);
    draft.agent.id = "new".into();
    let result = draft.save(&BrukCatalog::load_for_project(&root));
    assert!(
        matches!(result, Err(SaveAgentError::OutsideProject(_))),
        "{result:?}"
    );
    assert!(!elsewhere.path().join("new.md").exists());
}

#[cfg(unix)]
#[test]
fn a_failed_write_leaves_the_file_and_the_draft() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new(&[("a", "Text.\n")]);
    let mut draft = project.open("a");
    draft.agent.instructions = "Mine.".into();
    let catalog = project.catalog();
    let dir = project.path("agents");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let result = draft.save(&catalog);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(result, Err(SaveAgentError::Write { .. })),
        "{result:?}"
    );
    assert_eq!(project.read("agents/a.md"), "Text.\n");
    assert_eq!(draft.agent.instructions, "Mine.");
    draft.save(&catalog).unwrap();
}

#[test]
fn a_draft_stays_with_the_project_it_was_opened_in() {
    let one = Project::new(&[("a", "One.\n")]);
    let two = Project::new(&[("a", "Two.\n")]);
    let mut draft = one.open("a");
    draft.agent.instructions = "Edited.".into();
    // Whatever catalog is on screen by then.
    draft.save(&two.catalog()).unwrap();
    assert_eq!(one.read("agents/a.md"), "Edited.\n");
    assert_eq!(two.read("agents/a.md"), "Two.\n");
    // And it can't be opened from the other.
    let result = AgentDraft::open(two.root(), one.catalog().raw_agent("a").unwrap());
    assert!(matches!(result, Err(OpenAgentError::ReadOnly)));
    let builtin = AgentDraft::open(two.root(), two.catalog().raw_agent("reviewer").unwrap());
    assert!(matches!(builtin, Err(OpenAgentError::ReadOnly)));
}

#[test]
fn something_missing_blocks_only_the_edit_that_adds_it() {
    let source = "---\nextends: gone-base\nskills: [gone-skill]\nsubagents: [gone-agent]\ninclude_files: [gone.md]\n---\nText.\n";
    let project = Project::new(&[("a", source)]);
    let catalog = project.catalog();
    let mut draft = project.open("a");
    for field in [
        AgentField::Extends,
        AgentField::Skills,
        AgentField::Subagents,
        AgentField::IncludeFiles,
    ] {
        let problems = problems_of(&draft, &catalog, field);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].0, DiagnosticSeverity::Warning, "{problems:?}");
    }
    draft.agent.description = "Still saves.".into();
    let mut draft = draft.save(&catalog).unwrap();
    assert!(project.read("agents/a.md").contains("skills: [gone-skill]"));

    draft.agent.extends = Some("other-base".into());
    draft.agent.skills.push("other-skill".into());
    draft.agent.subagents.push("other-agent".into());
    draft.agent.include_files.push("../outside.md".into());
    draft.agent.include_files.push("other.md".into());
    assert_eq!(
        blocked_fields(draft.save(&catalog)),
        [
            AgentField::Extends,
            AgentField::Skills,
            AgentField::Subagents,
            AgentField::IncludeFiles,
            AgentField::IncludeFiles,
        ]
    );
}

#[test]
fn a_cycle_is_an_error_and_an_overruled_setting_a_warning() {
    let project = Project::new(&[
        (
            "base",
            "---\nmodel: opus\nsandbox: read_only\nskills: [minimal-diffs]\n---\nBase.\n",
        ),
        (
            "child",
            "---\nextends: base\nmodel: sonnet\nsandbox: read_only\n---\nChild.\n",
        ),
    ]);
    let catalog = project.catalog();
    let child = project.open("child");
    let inherited = child.inherited(&catalog);
    assert_eq!(
        inherited.model,
        Some(Inherited {
            value: "opus".to_owned(),
            from: "project/base".to_owned()
        })
    );
    assert_eq!(inherited.skills[0].from, "project/base");
    let [(severity, message)] = &problems_of(&child, &catalog, AgentField::Model)[..] else {
        panic!("expected one notice");
    };
    assert_eq!(*severity, DiagnosticSeverity::Warning);
    assert!(
        message.contains("project/base") && message.contains("opus"),
        "{message}"
    );
    // The same value as the base's overrules nothing.
    assert_eq!(problems_of(&child, &catalog, AgentField::Sandbox), []);

    let mut base = project.open("base");
    base.agent.extends = Some("child".into());
    let result = base.save(&catalog);
    let Err(SaveAgentError::Blocked(problems)) = &result else {
        panic!("{result:?}");
    };
    assert_eq!(problems[0].field, AgentField::Extends);
    assert!(
        problems[0]
            .message
            .contains("project/base -> project/child -> project/base"),
        "{problems:?}"
    );
}

#[test]
fn a_file_the_provider_also_loads_is_pointed_out() {
    let project = Project::new(&[("a", "---\ninclude_files: [docs/AGENTS.md]\n---\nText.\n")]);
    fs::create_dir(project.root().join("docs")).unwrap();
    fs::write(project.root().join("docs/AGENTS.md"), "Rules.").unwrap();
    let catalog = project.catalog();
    let mut draft = project.open("a");
    let problems = problems_of(&draft, &catalog, AgentField::IncludeFiles);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].1.contains("twice"), "{problems:?}");
    draft.agent.include_repo_instructions = Some(false);
    assert_eq!(problems_of(&draft, &catalog, AgentField::IncludeFiles), []);
}
