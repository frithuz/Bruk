//! The instructions Bruk itself gives an agent, put together in one place: a chat, a workflow
//! step, a subagent and the agent editor's preview all get their text from here.
//!
//! In order: the agent's own text, base first; the files the agents include; the skills attached
//! to it. A session that takes the repository's instructions adds the repository's skill list
//! after that ([`Instructions::push`]). What a provider loads by itself, such as `AGENTS.md`, is
//! never here.

use std::ops::Range;

use crate::definitions::{
    AgentDef, BrukCatalog, DefinitionStamp, ExtendsError, ResolvedAgent, SkillDef,
};
use crate::included_files::{
    IncludedFileError, IncludedFileRef, IncludedFiles, MAX_INCLUDED_FILES,
};

const SEPARATOR: &str = "\n\n";

/// Where a part of the instructions comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InstructionSource {
    /// The text of the agent itself or of one of its bases.
    Agent { canonical_id: String, name: String },
    /// A project file, and the agent that includes it.
    File { path: String, agent: String },
    /// A skill attached to the agent or the step.
    Skill { canonical_id: String, name: String },
    /// The list of the repository's own skills.
    RepositorySkills,
}

/// One part of the instructions. Ranges are bytes of [`Instructions::text`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionPart {
    pub source: InstructionSource,
    /// All it adds: the blank line before it, its heading and its text. The parts' ranges follow
    /// on from each other and cover the text, so each byte belongs to one part.
    pub range: Range<usize>,
    /// Its text alone, as the source has it.
    pub body: Range<usize>,
}

/// Instructions, and which source each part of them is from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instructions {
    text: String,
    parts: Vec<InstructionPart>,
}

impl Instructions {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn into_text(self) -> String {
        self.text
    }

    pub fn parts(&self) -> &[InstructionPart] {
        &self.parts
    }

    /// Adds `body`, trimmed, under `heading`. Blank text adds nothing, not even its heading.
    /// Returns whether it added something.
    pub fn push(&mut self, source: InstructionSource, heading: Option<&str>, body: &str) -> bool {
        let body = body.trim();
        if body.is_empty() {
            return false;
        }
        let start = self.text.len();
        if start > 0 {
            self.text.push_str(SEPARATOR);
        }
        if let Some(heading) = heading {
            self.text.push_str("## ");
            self.text.push_str(heading);
            self.text.push_str(SEPARATOR);
        }
        let body_start = self.text.len();
        self.text.push_str(body);
        self.parts.push(InstructionPart {
            source,
            range: start..self.text.len(),
            body: body_start..self.text.len(),
        });
        true
    }

    /// The part the byte `at` belongs to, as an index into [`Self::parts`].
    pub fn part_at(&self, at: usize) -> Option<usize> {
        let index = self.parts.partition_point(|part| part.range.end <= at);
        (index < self.parts.len()).then_some(index)
    }
}

/// Something the instructions should have and don't.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstructionProblem {
    /// The chain of bases ends early. What comes before the break is still there.
    #[error("{0}.")]
    Base(ExtendsError),
    #[error("The skill '{0}' isn't in this project's catalog.")]
    UnknownSkill(String),
    #[error("{path}, which {agent} includes, can't be used: {error}.")]
    File {
        path: String,
        agent: String,
        error: IncludedFileError,
    },
}

/// What [`assemble`] made of an agent and its skills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assembled {
    pub instructions: Instructions,
    /// The canonical ids of the attached skills, blank ones too.
    pub skill_ids: Vec<String>,
    /// What was found but has no text, so adds nothing.
    pub empty: Vec<InstructionSource>,
    /// Never empty when something is missing. A session must not start with any.
    pub problems: Vec<InstructionProblem>,
}

/// Puts together the instructions of `agent` with `skills`, which are references. A skill or file
/// named twice is there once, in the first place it's named.
pub(crate) fn assemble(
    catalog: &BrukCatalog,
    agent: Option<&ResolvedAgent>,
    skills: &[String],
    files: &IncludedFiles,
) -> Assembled {
    let mut out = Assembled::default();
    if let Some(agent) = agent {
        for block in &agent.instruction_blocks {
            let source = InstructionSource::Agent {
                canonical_id: block.canonical_id.clone(),
                name: block.name.clone(),
            };
            out.add(source, None, &agent.instructions[block.range.clone()]);
        }
        for (index, IncludedFileRef { path, agent }) in agent.include_files.iter().enumerate() {
            let text = if index < MAX_INCLUDED_FILES {
                files.text(path)
            } else {
                Err(IncludedFileError::TooMany)
            };
            match text {
                Ok(text) => {
                    let source = InstructionSource::File {
                        path: path.clone(),
                        agent: agent.clone(),
                    };
                    out.add(source, Some(&format!("File: {path}")), text);
                }
                Err(error) => out.problems.push(InstructionProblem::File {
                    path: path.clone(),
                    agent: agent.clone(),
                    error,
                }),
            }
        }
    }
    for reference in skills {
        let Some(skill) = catalog.resolve_skill(reference) else {
            let problem = InstructionProblem::UnknownSkill(reference.clone());
            if !out.problems.contains(&problem) {
                out.problems.push(problem);
            }
            continue;
        };
        out.add_skill(skill);
    }
    out
}

impl Assembled {
    fn add(&mut self, source: InstructionSource, heading: Option<&str>, body: &str) {
        if !self.instructions.push(source.clone(), heading, body) {
            self.empty.push(source);
        }
    }

    fn add_skill(&mut self, skill: &SkillDef) {
        let canonical_id = skill.canonical_id();
        if self.skill_ids.contains(&canonical_id) {
            return;
        }
        self.skill_ids.push(canonical_id.clone());
        let source = InstructionSource::Skill {
            canonical_id,
            name: skill.name.clone(),
        };
        self.add(
            source,
            Some(&format!("Skill: {}", skill.name)),
            &skill.instructions,
        );
    }
}

/// The instructions a new chat or step on an agent would get, before it's saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPreview {
    /// Without what comes below a base that can't be resolved.
    pub agent: ResolvedAgent,
    pub assembled: Assembled,
    /// The state its included files were in just before they were read.
    pub files: DefinitionStamp,
}

impl BrukCatalog {
    /// Resolves `leaf` and puts its instructions together as a session would, reading the files
    /// it includes as they are now. Starts nothing and needs no credentials. A step's own prompt
    /// and skills aren't the agent's, so they aren't here. Reads files: call it off the UI thread.
    pub fn preview_agent(&self, leaf: &AgentDef) -> AgentPreview {
        let (agent, broken) = self.resolve_agent_partly(leaf);
        let paths = || {
            agent
                .include_files
                .iter()
                .take(MAX_INCLUDED_FILES)
                .map(|file| file.path.as_str())
        };
        let (stamp, files) = match &self.project_root {
            Some(root) => (
                DefinitionStamp::default().including(root, paths()),
                IncludedFiles::read(root, paths()),
            ),
            None => Default::default(),
        };
        let mut assembled = assemble(self, Some(&agent), &agent.skills, &files);
        if let Some(err) = broken {
            assembled.problems.insert(0, InstructionProblem::Base(err));
        }
        AgentPreview {
            agent,
            assembled,
            files: stamp,
        }
    }
}

#[cfg(test)]
mod tests;
