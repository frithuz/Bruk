//! A project agent being written or edited, from before anything is on disk to its checked save.
//!
//! An edit is bound to the file it was opened from and to what that file said. Saving changes only
//! the fields that changed: comments, key order and keys Bruk doesn't read stay as they are.

use std::{
    collections::BTreeSet,
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use factory_types::{AgentProviderId, ProjectSandboxMode};
use serde_json::{Value, json};
use thiserror::Error;

use crate::chart::Document;
use crate::definitions::{
    AgentDef, AgentModels, BRUK_AGENTS_SUBDIR, BRUK_CONFIG_DIR, BrukCatalog, CatalogError,
    DefinitionOrigin, DefinitionRef, DiagnosticSeverity, ExtendsError, PROJECT_NAMESPACE,
    SubagentProblem, UnloadedKind, validate_identifier,
};
use crate::included_files::{IncludedFileError, normalize_included_path};
use crate::instructions::InstructionProblem;

/// Files some providers load by themselves when a session takes the repository's instructions.
const PROVIDER_INSTRUCTION_FILES: &[&str] = &[
    "AGENTS.md",
    "AGENTS.override.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
    "GEMINI.md",
];

/// A field of an agent, to show a problem next to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentField {
    Id,
    Name,
    Description,
    Extends,
    Instructions,
    IncludeFiles,
    Skills,
    Provider,
    Model,
    ReasoningEffort,
    Sandbox,
    RepoInstructions,
    Subagents,
    AllowTools,
    DenyTools,
    Mcp,
}

/// Something about a draft. An error blocks saving. A warning says what the agent will do
/// instead, or that something the saved agent already named is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftProblem {
    pub field: AgentField,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// A value an agent gets from a base, and the canonical id of the base that sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inherited<T> {
    pub value: T,
    pub from: String,
}

/// What an agent's bases give it. A base's setting stays whatever the agent says, and the agent's
/// lists come after the bases'.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InheritedSettings {
    pub provider: Option<Inherited<AgentProviderId>>,
    pub model: Option<Inherited<String>>,
    pub reasoning_effort: Option<Inherited<String>>,
    pub sandbox: Option<Inherited<ProjectSandboxMode>>,
    pub include_repo_instructions: Option<Inherited<bool>>,
    pub skills: Vec<Inherited<String>>,
    pub subagents: Vec<Inherited<String>>,
    pub allow_tools: Vec<Inherited<String>>,
    pub deny_tools: Vec<Inherited<String>>,
    pub mcp: Vec<Inherited<String>>,
    pub include_files: Vec<Inherited<String>>,
}

impl InheritedSettings {
    fn add(&mut self, base: &AgentDef) {
        let from = base.canonical_id();
        fn fill<T: Clone>(slot: &mut Option<Inherited<T>>, value: &Option<T>, from: &str) {
            if let (None, Some(value)) = (&slot, value) {
                *slot = Some(Inherited {
                    value: value.clone(),
                    from: from.to_owned(),
                });
            }
        }
        fill(&mut self.provider, &base.provider, &from);
        fill(&mut self.model, &base.model, &from);
        fill(&mut self.reasoning_effort, &base.reasoning_effort, &from);
        fill(&mut self.sandbox, &base.sandbox, &from);
        fill(
            &mut self.include_repo_instructions,
            &base.include_repo_instructions,
            &from,
        );
        for (list, values) in [
            (&mut self.skills, &base.skills),
            (&mut self.subagents, &base.subagents),
            (&mut self.allow_tools, &base.tools.allow),
            (&mut self.deny_tools, &base.tools.deny),
            (&mut self.mcp, &base.mcp),
            (&mut self.include_files, &base.include_files),
        ] {
            for value in values {
                if !list.iter().any(|item| item.value == *value) {
                    list.push(Inherited {
                        value: value.clone(),
                        from: from.clone(),
                    });
                }
            }
        }
    }
}

/// Why a draft wasn't saved. The draft itself is as it was.
#[derive(Debug, Error)]
pub enum SaveAgentError {
    #[error("Fix the fields marked below, then save again.")]
    Blocked(Vec<DraftProblem>),
    #[error("{0} changed outside this editor. Your edits are still here.")]
    Changed(String),
    #[error("{0} was deleted outside this editor. Your edits are still here.")]
    Deleted(String),
    #[error("{0} already exists, so Bruk left it alone.")]
    Exists(String),
    #[error("{0} leads outside the project, so Bruk won't write there.")]
    OutsideProject(String),
    #[error("Bruk can't change {path} without touching the rest of it: {reason}")]
    CantPatch { path: String, reason: String },
    #[error("Bruk couldn't save {path}: {source}")]
    Write { path: String, source: io::Error },
}

/// Why a definition can't be opened for editing.
#[derive(Debug, Error)]
pub enum OpenAgentError {
    #[error("Only the project's own agents can be edited here.")]
    ReadOnly,
    #[error("{0} isn't there any more.")]
    Deleted(String),
    #[error("{path} can't be opened: {reason}")]
    Unreadable { path: String, reason: String },
}

/// What the file of a draft says now, next to what it said when the draft was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskState {
    Same,
    Changed,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedAgent {
    path: PathBuf,
    source: String,
    agent: AgentDef,
    unknown_keys: Vec<String>,
}

/// A new or edited agent of one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDraft {
    project_root: PathBuf,
    /// The agent the fields were filled with: what the file says, or how a new one starts.
    start: AgentDef,
    /// Its file, once it has one.
    saved: Option<SavedAgent>,
    /// The fields as they are now.
    pub agent: AgentDef,
}

fn agents_dir(project_root: &Path) -> PathBuf {
    project_root.join(BRUK_CONFIG_DIR).join(BRUK_AGENTS_SUBDIR)
}

impl AgentDraft {
    /// An empty agent, on `base` when there is one.
    pub fn new(project_root: impl Into<PathBuf>, base: Option<String>) -> Self {
        let project_root = project_root.into();
        let agent = AgentDef {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            extends: base,
            provider: None,
            model: None,
            reasoning_effort: None,
            sandbox: None,
            tools: Default::default(),
            skills: Vec::new(),
            subagents: Vec::new(),
            include_repo_instructions: None,
            include_files: Vec::new(),
            mcp: Vec::new(),
            instructions: String::new(),
            origin: DefinitionOrigin::Project {
                file_path: PathBuf::new(),
            },
        };
        Self {
            project_root,
            start: agent.clone(),
            saved: None,
            agent,
        }
    }

    /// Opens the file `agent` was loaded from, as it is now.
    pub fn open(
        project_root: impl Into<PathBuf>,
        agent: &AgentDef,
    ) -> Result<Self, OpenAgentError> {
        let project_root = project_root.into();
        let DefinitionOrigin::Project { file_path } = &agent.origin else {
            return Err(OpenAgentError::ReadOnly);
        };
        let is_agent_file = file_path.parent() == Some(&agents_dir(&project_root))
            && file_path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        if !is_agent_file {
            return Err(OpenAgentError::ReadOnly);
        }
        let saved = SavedAgent::read(&project_root, file_path)?;
        Ok(Self {
            project_root,
            start: saved.agent.clone(),
            agent: saved.agent.clone(),
            saved: Some(saved),
        })
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Whether it has no file yet.
    pub fn is_new(&self) -> bool {
        self.saved.is_none()
    }

    pub fn has_edits(&self) -> bool {
        self.agent != self.start
    }

    pub fn discard_edits(&mut self) {
        self.agent = self.start.clone();
    }

    /// The file it's saved in, or will be, from the project folder.
    pub fn shown_path(&self) -> String {
        match &self.saved {
            Some(saved) => shown(&self.project_root, &saved.path),
            None => format!(
                "{BRUK_CONFIG_DIR}/{BRUK_AGENTS_SUBDIR}/{}.md",
                self.agent.id
            ),
        }
    }

    /// The keys of its file that Bruk doesn't read. Saving keeps them.
    pub fn unknown_keys(&self) -> &[String] {
        self.saved
            .as_ref()
            .map_or(&[], |saved| saved.unknown_keys.as_slice())
    }

    /// Compares its file with what it was opened from. Reads the file.
    pub fn disk_state(&self) -> DiskState {
        let Some(saved) = &self.saved else {
            return DiskState::Same;
        };
        match fs::read_to_string(&saved.path) {
            Ok(source) if source == saved.source => DiskState::Same,
            Err(err) if err.kind() == io::ErrorKind::NotFound => DiskState::Deleted,
            _ => DiskState::Changed,
        }
    }

    /// The draft on top of what its file says now: a field edited here stays as edited, any other
    /// takes the file's value. With the file gone, all of it is a new agent's.
    pub fn onto_disk(&self) -> Result<Self, OpenAgentError> {
        let Some(saved) = &self.saved else {
            return Ok(self.clone());
        };
        let now = match SavedAgent::read(&self.project_root, &saved.path) {
            Ok(now) => now,
            Err(OpenAgentError::Deleted(_)) => {
                let mut new = Self::new(self.project_root.clone(), None);
                new.agent = self.agent.clone();
                return Ok(new);
            }
            Err(err) => return Err(err),
        };
        let (from, mine) = (&self.start, &self.agent);
        let mut agent = now.agent.clone();
        macro_rules! keep_edited {
            ($($field:ident),+) => {
                $(if mine.$field != from.$field {
                    agent.$field = mine.$field.clone();
                })+
            };
        }
        keep_edited!(
            name,
            description,
            extends,
            provider,
            model,
            reasoning_effort,
            sandbox,
            skills,
            subagents,
            include_repo_instructions,
            include_files,
            mcp,
            instructions
        );
        if mine.tools.allow != from.tools.allow {
            agent.tools.allow = mine.tools.allow.clone();
        }
        if mine.tools.deny != from.tools.deny {
            agent.tools.deny = mine.tools.deny.clone();
        }
        Ok(Self {
            project_root: self.project_root.clone(),
            start: now.agent.clone(),
            saved: Some(now),
            agent,
        })
    }

    /// What the bases it names give it, as far as they can be resolved.
    pub fn inherited(&self, catalog: &BrukCatalog) -> InheritedSettings {
        let (bases, _) = catalog.agent_bases(&self.agent);
        let mut settings = InheritedSettings::default();
        for base in bases {
            settings.add(base);
        }
        settings
    }

    /// Checks the draft against the project's definitions. Reads no files: what an included file
    /// says is in `files`, the problems of the preview of this same draft.
    ///
    /// Something missing blocks saving only when this edit adds it. What the saved agent already
    /// named may be back tomorrow, and must not stand in the way of another change.
    pub fn check(&self, catalog: &BrukCatalog, files: &[InstructionProblem]) -> Vec<DraftProblem> {
        let mut problems = Vec::new();
        let agent = &self.agent;
        let had = |before: &[String], value: &str| {
            self.saved.is_some() && before.iter().any(|item| item == value)
        };
        let mut add = |field, severity, message: String| {
            problems.push(DraftProblem {
                field,
                severity,
                message,
            });
        };
        let missing = |known: bool| {
            if known {
                DiagnosticSeverity::Warning
            } else {
                DiagnosticSeverity::Error
            }
        };
        use DiagnosticSeverity::{Error, Warning};

        if agent.id.trim().is_empty() {
            add(AgentField::Id, Error, "Give the agent an ID.".to_owned());
        } else if validate_identifier(&agent.id).is_err() {
            add(
                AgentField::Id,
                Error,
                "Use only lowercase letters, digits, hyphens and underscores.".to_owned(),
            );
        } else if self.saved.is_none() {
            let canonical = format!("{PROJECT_NAMESPACE}/{}", agent.id);
            let unloaded = catalog.unloaded.iter().find(|file| {
                file.kind == UnloadedKind::Agent
                    && file.namespace == PROJECT_NAMESPACE
                    && (file.id == agent.id || file.path == self.shown_path())
            });
            if catalog.raw_agent(&canonical).is_some() {
                add(
                    AgentField::Id,
                    Error,
                    format!("This project already has an agent '{}'.", agent.id),
                );
            } else if let Some(file) = unloaded {
                add(
                    AgentField::Id,
                    Error,
                    format!("{} already has this ID, but doesn't load.", file.path),
                );
            } else if let Some(other) = catalog.raw_agent(&agent.id) {
                add(
                    AgentField::Id,
                    Warning,
                    format!(
                        "In this project, it's used in place of {} ({}). Extend that one to keep \
                         its instructions.",
                        other.name,
                        other.origin.badge_label()
                    ),
                );
            }
        }

        let (bases, broken) = catalog.agent_bases(agent);
        if let Some(err) = broken {
            let known = self.saved.is_some() && self.start.extends == agent.extends;
            let message = match err {
                ExtendsError::Cycle(chain) => {
                    format!("An agent can't extend itself through its bases: {chain}.")
                }
                ExtendsError::NotFound { agent: by, base } if by == agent.canonical_id() => {
                    format!("The base agent '{base}' isn't in this project's catalog.")
                }
                ExtendsError::NotFound { agent: by, base } => {
                    format!(
                        "Its base {by} extends '{base}', which isn't in this project's catalog."
                    )
                }
            };
            add(AgentField::Extends, missing(known), message);
        }
        let mut inherited = InheritedSettings::default();
        for base in &bases {
            inherited.add(base);
        }
        let mut overruled = |field, base: Option<(String, &str)>| {
            if let Some((value, from)) = base {
                add(
                    field,
                    Warning,
                    format!(
                        "{from} sets this to {value}, and a base's setting stays. Yours has no effect."
                    ),
                );
            }
        };
        fn differs<'a, T: PartialEq>(
            mine: &Option<T>,
            base: &'a Option<Inherited<T>>,
            show: impl Fn(&T) -> String,
        ) -> Option<(String, &'a str)> {
            let (mine, base) = (mine.as_ref()?, base.as_ref()?);
            (*mine != base.value).then(|| (show(&base.value), base.from.as_str()))
        }
        overruled(
            AgentField::Provider,
            differs(&agent.provider, &inherited.provider, ToString::to_string),
        );
        overruled(
            AgentField::Model,
            differs(&tidy(&agent.model), &inherited.model, Clone::clone),
        );
        overruled(
            AgentField::ReasoningEffort,
            differs(
                &tidy(&agent.reasoning_effort),
                &inherited.reasoning_effort,
                Clone::clone,
            ),
        );
        overruled(
            AgentField::Sandbox,
            differs(&agent.sandbox, &inherited.sandbox, |mode| {
                mode.label().to_owned()
            }),
        );
        overruled(
            AgentField::RepoInstructions,
            differs(
                &agent.include_repo_instructions,
                &inherited.include_repo_instructions,
                |on| if *on { "on" } else { "off" }.to_owned(),
            ),
        );

        for skill in &agent.skills {
            if catalog.resolve_skill(skill).is_none() {
                add(
                    AgentField::Skills,
                    missing(had(&self.start.skills, skill)),
                    format!(
                        "The skill '{skill}' isn't in this project's catalog. Chats and steps with \
                         this agent can't start without it."
                    ),
                );
            }
        }

        let (resolved, _) = catalog.resolve_agent_partly(agent);
        for problem in catalog.subagent_problems(
            &resolved,
            resolved.provider.as_ref(),
            &AgentModels::default(),
        ) {
            let (field, known) = match &problem {
                SubagentProblem::DeniesBrukTools { .. } => (AgentField::DenyTools, true),
                SubagentProblem::Unknown { subagent }
                | SubagentProblem::Unresolved { subagent, .. }
                | SubagentProblem::UnknownSkill { subagent, .. }
                | SubagentProblem::DeclaresSubagents { subagent, .. }
                | SubagentProblem::ModelNotOffered { subagent, .. } => (
                    AgentField::Subagents,
                    // One a base names isn't this edit's to fix.
                    !agent.subagents.contains(subagent) || had(&self.start.subagents, subagent),
                ),
            };
            let severity = if problem.severity() == Error {
                missing(known)
            } else {
                Warning
            };
            let mut message = problem.to_string();
            if let Some(first) = message.get(..1) {
                message = format!("{}{}.", first.to_uppercase(), &message[1..]);
            }
            add(field, severity, message);
        }

        if let Some(config) = catalog.project_mcp.config() {
            for server in &agent.mcp {
                if !config.servers.iter().any(|known| known.name == *server) {
                    add(
                        AgentField::Mcp,
                        Warning,
                        format!("{} has no server '{server}'.", config.file.relative_path()),
                    );
                }
            }
        } else if !agent.mcp.is_empty() {
            add(
                AgentField::Mcp,
                Warning,
                "This project has no MCP servers that load.".to_owned(),
            );
        }

        for path in &agent.include_files {
            if normalize_included_path(path).is_err() {
                add(
                    AgentField::IncludeFiles,
                    missing(had(&self.start.include_files, path)),
                    format!(
                        "Can't include '{path}': {}.",
                        IncludedFileError::InvalidPath
                    ),
                );
            }
        }
        for problem in files {
            if let InstructionProblem::File { path, error, .. } = problem
                && *error != IncludedFileError::InvalidPath
            {
                let is = |item: &String| normalize_included_path(item).as_ref() == Ok(path);
                let known = !agent.include_files.iter().any(is)
                    || self.saved.is_some() && self.start.include_files.iter().any(is);
                add(
                    AgentField::IncludeFiles,
                    missing(known),
                    format!("Can't include '{path}': {error}."),
                );
            }
        }
        if resolved.include_repo_instructions {
            let read_twice: BTreeSet<&str> = resolved
                .include_files
                .iter()
                .filter_map(|file| file.path.rsplit('/').next())
                .filter(|name| PROVIDER_INSTRUCTION_FILES.contains(name))
                .collect();
            for name in read_twice {
                add(
                    AgentField::IncludeFiles,
                    Warning,
                    format!(
                        "A provider that loads {name} by itself will have it twice. Leave it out \
                         here, or turn off repository instructions."
                    ),
                );
            }
        }
        problems
    }

    /// Writes the draft: a new agent to `<id>.md` in the project's agents, an edited one to the
    /// file it came from. The result is the draft of what's now on disk. Reads and writes files.
    pub fn save(&self, catalog: &BrukCatalog) -> Result<Self, SaveAgentError> {
        let preview = catalog.preview_agent(&self.agent);
        let blocking: Vec<DraftProblem> = self
            .check(catalog, &preview.assembled.problems)
            .into_iter()
            .filter(|problem| problem.severity == DiagnosticSeverity::Error)
            .collect();
        if !blocking.is_empty() {
            return Err(SaveAgentError::Blocked(blocking));
        }
        let shown_path = self.shown_path();
        let markdown = self
            .markdown()
            .map_err(|reason| SaveAgentError::CantPatch {
                path: shown_path.clone(),
                reason,
            })?;
        let write_error = |source| SaveAgentError::Write {
            path: shown_path.clone(),
            source,
        };
        let root = fs::canonicalize(&self.project_root).map_err(write_error)?;
        let (path, target, expected) = match &self.saved {
            Some(saved) => {
                let target = match fs::canonicalize(&saved.path) {
                    Ok(target) => target,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return Err(SaveAgentError::Deleted(shown_path));
                    }
                    Err(err) => return Err(write_error(err)),
                };
                // Writing to where a link leads keeps the link.
                (saved.path.clone(), target, Some(saved.source.as_str()))
            }
            None => {
                let dir = create_agents_dir(&root).map_err(write_error)?;
                let name = format!("{}.md", self.agent.id);
                let path = agents_dir(&self.project_root).join(&name);
                let Some(dir) = dir else {
                    return Err(SaveAgentError::OutsideProject(shown_path));
                };
                (path, dir.join(&name), None)
            }
        };
        if !target.starts_with(&root) {
            return Err(SaveAgentError::OutsideProject(shown_path));
        }
        crate::source::write_checked(&target, expected, &markdown).map_err(|err| {
            if err.kind() != io::ErrorKind::AlreadyExists {
                write_error(err)
            } else if expected.is_none() {
                SaveAgentError::Exists(shown_path.clone())
            } else if target.exists() {
                SaveAgentError::Changed(shown_path.clone())
            } else {
                SaveAgentError::Deleted(shown_path.clone())
            }
        })?;
        log::info!(
            "catalog.agent_saved id={:?} path={shown_path}",
            self.agent.id
        );
        let saved = SavedAgent::parse(&self.project_root, &path, markdown).map_err(|err| {
            SaveAgentError::CantPatch {
                path: shown_path,
                reason: err.to_string(),
            }
        })?;
        Ok(Self {
            project_root: self.project_root.clone(),
            start: saved.agent.clone(),
            agent: saved.agent.clone(),
            saved: Some(saved),
        })
    }

    /// The file with the draft's changes in it, and nothing else changed. Reads back as exactly
    /// the draft, or it's an error.
    fn markdown(&self) -> Result<String, String> {
        // What reading the fields back from a file would make of them.
        let wanted = AgentDef::parse_markdown(
            &self.agent.id,
            &self.agent.to_markdown().map_err(|err| err.to_string())?,
            self.agent.origin.clone(),
            "draft",
        )
        .map_err(|err| err.to_string())?;
        let Some(saved) = &self.saved else {
            return wanted.to_markdown().map_err(|err| err.to_string());
        };
        if wanted == saved.agent {
            return Ok(saved.source.clone());
        }
        let edited = patch(&saved.source, &saved.agent, &wanted)?;
        let (agent, unknown_keys) = saved
            .reparse(&edited)
            .map_err(|err| format!("the result doesn't read back ({err})"))?;
        if agent != wanted || unknown_keys != saved.unknown_keys {
            return Err("the result doesn't read back as what's shown here".to_owned());
        }
        Ok(edited)
    }
}

fn tidy(text: &Option<String>) -> Option<String> {
    text.as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn shown(project_root: &Path, path: &Path) -> String {
    path.strip_prefix(project_root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// Creates the agents folder of the project at `root`, a canonical path, one folder at a time so
/// that none is made through a link that leads out. `None` when one does.
fn create_agents_dir(root: &Path) -> io::Result<Option<PathBuf>> {
    let mut dir = root.to_path_buf();
    for name in Path::new(BRUK_CONFIG_DIR).join(BRUK_AGENTS_SUBDIR).iter() {
        dir.push(name);
        match fs::create_dir(&dir) {
            Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
            _ => {}
        }
        dir = fs::canonicalize(&dir)?;
        if !dir.starts_with(root) {
            return Ok(None);
        }
    }
    Ok(Some(dir))
}

impl SavedAgent {
    fn read(project_root: &Path, path: &Path) -> Result<Self, OpenAgentError> {
        let source = fs::read_to_string(path).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => OpenAgentError::Deleted(shown(project_root, path)),
            _ => OpenAgentError::Unreadable {
                path: shown(project_root, path),
                reason: err.to_string(),
            },
        })?;
        Self::parse(project_root, path, source).map_err(|err| OpenAgentError::Unreadable {
            path: shown(project_root, path),
            reason: err.to_string(),
        })
    }

    fn parse(project_root: &Path, path: &Path, source: String) -> Result<Self, CatalogError> {
        let (agent, unknown_keys) = parse_file(path, &source, &shown(project_root, path))?;
        Ok(Self {
            path: path.to_path_buf(),
            source,
            agent,
            unknown_keys,
        })
    }

    fn reparse(&self, source: &str) -> Result<(AgentDef, Vec<String>), CatalogError> {
        parse_file(&self.path, source, "draft")
    }
}

fn parse_file(
    path: &Path,
    source: &str,
    shown_path: &str,
) -> Result<(AgentDef, Vec<String>), CatalogError> {
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    AgentDef::parse_markdown_and_unknown_keys(
        stem.unwrap_or_default(),
        source,
        DefinitionOrigin::Project {
            file_path: path.to_path_buf(),
        },
        shown_path,
    )
}

/// Where the frontmatter's YAML and the text after it are in a definition file. Finds what
/// [`crate::definitions::split_frontmatter`] does, in the file's own bytes.
struct Layout {
    yaml: Option<Range<usize>>,
    body: Range<usize>,
}

fn layout(source: &str) -> Result<Layout, String> {
    let is_fence = |line: &str| line.trim_end_matches(['\r', '\n']) == "---";
    let start = source.len() - source.trim_start_matches('\u{feff}').len();
    let mut lines = source[start..].split_inclusive('\n');
    let mut at = start;
    let Some(open) = lines.next().filter(|line| is_fence(line)) else {
        return Ok(Layout {
            yaml: None,
            body: start..source.len(),
        });
    };
    at += open.len();
    let yaml_start = at;
    for line in lines {
        let end = at + line.len();
        if is_fence(line) {
            return Ok(Layout {
                yaml: Some(yaml_start..at),
                body: end..source.len(),
            });
        }
        at = end;
    }
    Err("its frontmatter has no closing '---'".to_owned())
}

fn patch(source: &str, from: &AgentDef, to: &AgentDef) -> Result<String, String> {
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let Layout { yaml, body } = layout(source)?;
    let before = yaml.as_ref().map_or("", |range| &source[range.clone()]);
    let after = patch_yaml(before, from, to, eol)?;
    let mut text = match &yaml {
        Some(range) => format!(
            "{}{after}{}",
            &source[..range.start],
            &source[range.end..body.start]
        ),
        None if after.is_empty() => source[..body.start].to_owned(),
        None => format!("{}---{eol}{after}---{eol}{eol}", &source[..body.start]),
    };
    let body = &source[body];
    if from.instructions == to.instructions {
        text.push_str(body);
        return Ok(text);
    }
    let instructions = to.instructions.replace('\n', eol);
    let old = body.trim();
    if old.is_empty() || instructions.is_empty() {
        text.truncate(text.trim_end().len());
        text.push_str(eol);
        if !instructions.is_empty() {
            if !text.trim().is_empty() {
                text.push_str(eol);
            }
            text.push_str(&instructions);
            text.push_str(eol);
        }
    } else {
        let start = body.len() - body.trim_start().len();
        text.push_str(&body[..start]);
        text.push_str(&instructions);
        text.push_str(&body[start + old.len()..]);
    }
    Ok(text)
}

/// `yaml` with only the keys whose fields differ changed.
fn patch_yaml(yaml: &str, from: &AgentDef, to: &AgentDef, eol: &str) -> Result<String, String> {
    let mut yaml = Frontmatter {
        text: yaml.to_owned(),
        eol,
    };
    let text = |value: &str| (!value.is_empty()).then(|| json!(value));
    if from.name != to.name {
        yaml.set("/name", text(&to.name))?;
    }
    if from.description != to.description {
        yaml.set("/description", text(&to.description))?;
    }
    if from.extends != to.extends {
        yaml.set("/extends", to.extends.as_ref().map(|id| json!(id)))?;
    }
    if from.provider != to.provider {
        yaml.set("/provider", to.provider.as_ref().map(|id| json!(id)))?;
    }
    if from.model != to.model {
        yaml.set("/model", to.model.as_ref().map(|id| json!(id)))?;
    }
    if from.reasoning_effort != to.reasoning_effort {
        let effort = to.reasoning_effort.as_ref().map(|effort| json!(effort));
        yaml.set("/reasoning_effort", effort)?;
    }
    if from.sandbox != to.sandbox {
        yaml.set("/sandbox", to.sandbox.map(|mode| json!(mode)))?;
    }
    if from.include_repo_instructions != to.include_repo_instructions {
        let on = to.include_repo_instructions.map(|on| json!(on));
        yaml.set("/include_repo_instructions", on)?;
    }
    for (key, from, to) in [
        ("/include_files", &from.include_files, &to.include_files),
        ("/skills", &from.skills, &to.skills),
        ("/subagents", &from.subagents, &to.subagents),
        ("/mcp", &from.mcp, &to.mcp),
    ] {
        if from != to {
            yaml.set_list(key, to)?;
        }
    }
    if from.tools != to.tools {
        if !yaml.value("/tools")?.is_some_and(|tools| tools.is_object()) {
            yaml.set("/tools", None)?;
        }
        if from.tools.allow != to.tools.allow {
            yaml.set_list("/tools/allow", &to.tools.allow)?;
        }
        if from.tools.deny != to.tools.deny {
            yaml.set_list("/tools/deny", &to.tools.deny)?;
        }
        let emptied = yaml
            .value("/tools")?
            .is_some_and(|tools| tools.as_object().is_some_and(|map| map.is_empty()));
        if emptied {
            yaml.set("/tools", None)?;
        }
    }
    Ok(yaml.text)
}

struct Frontmatter<'a> {
    text: String,
    eol: &'a str,
}

impl Frontmatter<'_> {
    fn is_blank(&self) -> bool {
        self.text
            .lines()
            .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
    }

    fn document(&self) -> Result<Document, String> {
        Document::parse_draft(&self.text).map_err(|err| err.to_string())
    }

    fn value(&self, pointer: &str) -> Result<Option<Value>, String> {
        if self.is_blank() {
            return Ok(None);
        }
        Ok(self.document()?.authored().pointer(pointer).cloned())
    }

    fn set(&mut self, pointer: &str, value: Option<Value>) -> Result<(), String> {
        let exists = self.value(pointer)?.is_some();
        let edited = match value {
            None if !exists => return Ok(()),
            None => self.document()?.delete(pointer),
            // There's no mapping to add a key to yet.
            Some(value) if self.is_blank() => {
                let nested = pointer.trim_start_matches('/').rsplit('/');
                let map = nested.fold(value, |inner, key| json!({ key: inner }));
                let line = serde_saphyr::to_string(&map).map_err(|err| err.to_string())?;
                if !self.text.is_empty() && !self.text.ends_with('\n') {
                    self.text.push_str(self.eol);
                }
                self.text.push_str(&line.replace('\n', self.eol));
                return Ok(());
            }
            Some(value) => self.document()?.set(pointer, value),
        };
        self.take(&edited.map_err(|err| err.to_string())?);
        Ok(())
    }

    fn take(&mut self, document: &Document) {
        self.text = document.source().to_owned();
        // Deleting the last key leaves an empty map, which is no frontmatter at all.
        if self.text.trim() == "{}" {
            self.text.clear();
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push_str(self.eol);
        }
    }

    /// Adds and removes entries in place where that gives `wanted`, so the notes next to the
    /// others stay. A new order rewrites the list.
    fn set_list(&mut self, pointer: &str, wanted: &[String]) -> Result<(), String> {
        if wanted.is_empty() {
            return self.set(pointer, None);
        }
        if let Some(Value::Array(items)) = self.value(pointer)?
            && let Some(items) = items
                .iter()
                .map(|item| item.as_str().map(str::trim))
                .collect::<Option<Vec<_>>>()
        {
            let mut kept = Vec::new();
            let mut dropped = Vec::new();
            for (index, item) in items.iter().enumerate() {
                if wanted.iter().any(|value| value == item) && !kept.contains(item) {
                    kept.push(*item);
                } else {
                    dropped.push(index);
                }
            }
            if !kept.is_empty() && wanted.iter().zip(&kept).all(|(a, b)| a == b) {
                let edit = || {
                    let mut document = self.document().ok()?;
                    for value in &wanted[kept.len()..] {
                        document = document.push(pointer, json!(value)).ok()?;
                    }
                    for index in dropped.iter().rev() {
                        document = document.delete(&format!("{pointer}/{index}")).ok()?;
                    }
                    Some(document)
                };
                if let Some(document) = edit() {
                    self.take(&document);
                    return Ok(());
                }
            }
        }
        self.set(pointer, Some(json!(wanted)))
    }
}

/// The part of `reference` people know a definition by: its id without the namespace.
pub fn short_reference(reference: &str) -> String {
    DefinitionRef::parse(reference).map_or_else(|| reference.to_owned(), |parsed| parsed.id)
}

#[cfg(test)]
mod tests;
