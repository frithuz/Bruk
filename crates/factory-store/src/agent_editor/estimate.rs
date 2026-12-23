//! What an open agent's instructions are made of and about how many tokens they have, worked out
//! away from the UI thread. Offline: it reads the project's files and nothing else.

use std::{ops::Range, sync::Arc};

use factory_tokens::{DisplaySpan, Token, TokenError, display_spans, intersecting, tokenize};
use factory_workflows::{
    BrukCatalog,
    agent_draft::{AgentDraft, DiskState, DraftProblem},
    definitions::{DefinitionStamp, ResolvedAgent},
    instructions::{InstructionProblem, InstructionSource, Instructions},
};

/// A text and its tokens. The ranges are only right for this very text, so the two stay together.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Tokenized {
    pub text: String,
    pub tokens: Vec<Token>,
    /// The tokens in pieces that can be drawn, none of which cuts a character.
    pub spans: Vec<DisplaySpan>,
}

impl Tokenized {
    pub fn new(text: &str) -> Result<Self, TokenError> {
        let tokens = tokenize(text)?;
        Ok(Self {
            spans: display_spans(text, &tokens),
            tokens,
            text: text.to_owned(),
        })
    }

    /// The indexes of the tokens that have any of `bytes` in them.
    pub fn intersecting(&self, bytes: Range<usize>) -> Range<usize> {
        intersecting(&self.tokens, bytes)
    }

    /// The tokens of `text`, which are `previous` when that has the same text.
    fn reusing(previous: Option<&Arc<Self>>, text: &str) -> Result<Arc<Self>, TokenError> {
        match previous.filter(|previous| previous.text == text) {
            Some(previous) => Ok(Arc::clone(previous)),
            None => Self::new(text).map(Arc::new),
        }
    }
}

/// One source's part of the instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstimatePart {
    pub source: InstructionSource,
    /// The tokens that start in its part of the text. A token that runs into the next part is
    /// this one's, so the parts add up to the total.
    pub tokens: usize,
    /// Its place in [`Instructions::parts`].
    pub index: usize,
}

/// The instructions of one revision of a draft, and their estimate.
#[derive(Debug, PartialEq, Eq)]
pub struct AgentEstimate {
    pub agent: ResolvedAgent,
    pub instructions: Instructions,
    /// The tokens of [`Self::instructions`].
    pub assembled: Arc<Tokenized>,
    /// The tokens of the text the editor has, before anything is trimmed or added.
    pub own: Arc<Tokenized>,
    /// In the order they're in the text.
    pub parts: Vec<EstimatePart>,
    /// What was found but has no text.
    pub empty: Vec<InstructionSource>,
    /// What's missing from the text. The estimate counts only the rest.
    pub problems: Vec<InstructionProblem>,
    /// What was left out of the repository's skill list.
    pub warnings: Vec<String>,
}

impl AgentEstimate {
    pub fn total(&self) -> usize {
        self.assembled.tokens.len()
    }

    /// Whether something the agent asks for isn't in the count.
    pub fn is_partial(&self) -> bool {
        !self.problems.is_empty() || !self.warnings.is_empty()
    }
}

pub(super) struct Request {
    pub(super) draft: AgentDraft,
    pub(super) catalog: BrukCatalog,
    pub(super) previous: Option<Arc<AgentEstimate>>,
}

pub(super) struct Answer {
    pub(super) disk: DiskState,
    /// The draft of what the file says now, when it changed and there were no edits to lose.
    pub(super) reopened: Option<AgentDraft>,
    pub(super) problems: Vec<DraftProblem>,
    pub(super) files: DefinitionStamp,
    pub(super) paths: Vec<String>,
    pub(super) estimate: Result<Arc<AgentEstimate>, String>,
}

pub(super) fn estimate(request: Request) -> Answer {
    let Request {
        mut draft,
        catalog,
        previous,
    } = request;
    let mut disk = draft.disk_state();
    let mut reopened = None;
    if disk == DiskState::Changed
        && !draft.has_edits()
        && let Ok(now) = draft.onto_disk()
    {
        disk = DiskState::Same;
        reopened = Some(now.clone());
        draft = now;
    }
    let preview = catalog.preview_agent(&draft.agent);
    let problems = draft.check(&catalog, &preview.assembled.problems);
    let paths = preview
        .agent
        .include_files
        .iter()
        .map(|file| file.path.clone())
        .collect();
    let mut instructions = preview.assembled.instructions;
    let mut warnings = Vec::new();
    if preview.agent.include_repo_instructions
        && let Some(skills) =
            factory_modules::repository_skills(draft.project_root(), &mut warnings)
    {
        instructions.push(InstructionSource::RepositorySkills, None, &skills);
    }
    let counted = || -> Result<Arc<AgentEstimate>, TokenError> {
        let previous = previous.as_deref();
        let assembled =
            Tokenized::reusing(previous.map(|old| &old.assembled), instructions.text())?;
        let own = Tokenized::reusing(previous.map(|old| &old.own), &draft.agent.instructions)?;
        Ok(Arc::new(AgentEstimate {
            parts: attribute(&instructions, &assembled.tokens),
            agent: preview.agent,
            instructions,
            assembled,
            own,
            empty: preview.assembled.empty,
            problems: preview.assembled.problems,
            warnings,
        }))
    };
    Answer {
        disk,
        reopened,
        problems,
        files: preview.files,
        paths,
        estimate: counted().map_err(|err| err.to_string()),
    }
}

fn attribute(instructions: &Instructions, tokens: &[Token]) -> Vec<EstimatePart> {
    let mut parts: Vec<EstimatePart> = instructions
        .parts()
        .iter()
        .enumerate()
        .map(|(index, part)| EstimatePart {
            source: part.source.clone(),
            tokens: 0,
            index,
        })
        .collect();
    for token in tokens {
        if let Some(index) = instructions.part_at(token.bytes.start) {
            parts[index].tokens += 1;
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use tempfile::TempDir;

    use super::*;

    fn write(root: &Path, name: &str, text: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn project() -> TempDir {
        let temp = TempDir::new().unwrap();
        write(
            temp.path(),
            ".agents/bruk/agents/base.md",
            "---\nskills: [style]\n---\nBase rules.\n",
        );
        write(
            temp.path(),
            ".agents/bruk/agents/child.md",
            "---\nextends: base\ninclude_files: [docs/guide.md]\n---\nRead AGENTS.md before editing.\n",
        );
        write(temp.path(), ".agents/bruk/skills/style.md", "Be brief.\n");
        write(
            temp.path(),
            "docs/guide.md",
            "A guide 🇳🇴 with **bold** words.\n",
        );
        temp
    }

    fn open(root: &Path, id: &str) -> (AgentDraft, BrukCatalog) {
        let catalog = BrukCatalog::load_for_project(root);
        let draft = AgentDraft::open(root, catalog.raw_agent(id).unwrap()).unwrap();
        (draft, catalog)
    }

    fn count(
        draft: &AgentDraft,
        catalog: &BrukCatalog,
        previous: Option<Arc<AgentEstimate>>,
    ) -> (Answer, Arc<AgentEstimate>) {
        let answer = estimate(Request {
            draft: draft.clone(),
            catalog: catalog.clone(),
            previous,
        });
        let counted = answer.estimate.clone().unwrap();
        (answer, counted)
    }

    #[test]
    fn the_parts_add_up_to_one_count_of_the_whole_text() {
        let temp = project();
        let (draft, catalog) = open(temp.path(), "child");
        let (answer, counted) = count(&draft, &catalog, None);
        assert_eq!(answer.paths, ["docs/guide.md"]);
        assert_eq!(
            counted.total(),
            factory_tokens::count(counted.instructions.text()).unwrap()
        );
        assert_eq!(counted.parts.len(), 4);
        assert_eq!(
            counted.parts.iter().map(|part| part.tokens).sum::<usize>(),
            counted.total()
        );
        assert!(counted.parts.iter().all(|part| part.tokens > 0));
        assert_eq!(counted.own.tokens.len(), 7);
        assert!(!counted.is_partial());
    }

    #[test]
    fn an_edit_a_file_and_a_skill_each_change_the_estimate_before_any_save() {
        let temp = project();
        let (mut draft, catalog) = open(temp.path(), "child");
        let (_, first) = count(&draft, &catalog, None);
        let (_, same) = count(&draft, &catalog, Some(Arc::clone(&first)));
        assert!(Arc::ptr_eq(&first.assembled, &same.assembled));

        draft.agent.instructions.push_str(" And then some more.");
        let (_, edited) = count(&draft, &catalog, Some(Arc::clone(&first)));
        assert!(edited.total() > first.total());
        assert!(edited.own.text.ends_with("some more."));

        write(
            temp.path(),
            "docs/guide.md",
            "Now a much longer guide than it was before.\n",
        );
        let (answer, longer) = count(&draft, &catalog, Some(Arc::clone(&edited)));
        assert_ne!(longer.assembled.text, edited.assembled.text);
        assert!(Arc::ptr_eq(&edited.own, &longer.own));
        assert_ne!(answer.files, DefinitionStamp::default());

        write(
            temp.path(),
            ".agents/bruk/skills/style.md",
            "Be brief, always and everywhere.\n",
        );
        let reloaded = BrukCatalog::load_for_project(temp.path());
        let (_, skill) = count(&draft, &reloaded, Some(Arc::clone(&longer)));
        assert!(skill.total() > longer.total());

        fs::remove_file(temp.path().join("docs/guide.md")).unwrap();
        let (_, gone) = count(&draft, &catalog, None);
        assert!(gone.is_partial());
        assert_eq!(gone.parts.len(), 3);
        assert!(
            !temp
                .path()
                .join(".agents/bruk/agents/child.md")
                .metadata()
                .unwrap()
                .permissions()
                .readonly()
        );
        assert!(draft.has_edits());
    }

    #[test]
    fn a_changed_file_is_followed_only_without_edits() {
        let temp = project();
        let (mut draft, catalog) = open(temp.path(), "base");
        write(temp.path(), ".agents/bruk/agents/base.md", "New rules.\n");
        let (answer, counted) = count(&draft, &catalog, None);
        assert_eq!(answer.disk, DiskState::Same);
        assert_eq!(answer.reopened.unwrap().agent.instructions, "New rules.");
        assert_eq!(counted.own.text, "New rules.");

        draft.agent.description = "Mine".into();
        let (answer, counted) = count(&draft, &catalog, None);
        assert_eq!(answer.disk, DiskState::Changed);
        assert!(answer.reopened.is_none());
        assert_eq!(counted.own.text, "Base rules.");
    }

    #[test]
    fn an_empty_agent_and_a_large_file_both_count() {
        let temp = TempDir::new().unwrap();
        let catalog = BrukCatalog::load_for_project(temp.path());
        let mut draft = AgentDraft::new(temp.path(), None);
        let (_, empty) = count(&draft, &catalog, None);
        assert_eq!((empty.total(), empty.parts.len()), (0, 0));

        write(
            temp.path(),
            "large.md",
            &"Some words, again and again.\n".repeat(8_000),
        );
        draft.agent.include_files = vec!["large.md".into()];
        let (_, large) = count(&draft, &catalog, None);
        assert!(large.total() > 40_000, "{}", large.total());
        assert_eq!(large.parts[0].tokens, large.total());
    }

    #[test]
    fn the_repositorys_skills_count_only_when_the_session_lists_them() {
        let temp = TempDir::new().unwrap();
        write(
            temp.path(),
            ".agents/skills/commit/SKILL.md",
            "---\nname: commit\ndescription: Write a commit\n---\nThe body, which waits.\n",
        );
        for args in [&["init", "-q"][..], &["add", "."]] {
            let git = std::process::Command::new("git")
                .args(args)
                .current_dir(temp.path())
                .output()
                .unwrap();
            assert!(git.status.success(), "{git:?}");
        }
        let catalog = BrukCatalog::load_for_project(temp.path());
        let mut draft = AgentDraft::new(temp.path(), None);
        draft.agent.instructions = "Text.".into();
        let (_, listed) = count(&draft, &catalog, None);
        assert_eq!(listed.parts[1].source, InstructionSource::RepositorySkills);
        assert!(listed.assembled.text.contains("commit — Write a commit"));
        assert!(!listed.assembled.text.contains("which waits"));
        draft.agent.include_repo_instructions = Some(false);
        let (_, unlisted) = count(&draft, &catalog, None);
        assert_eq!(unlisted.assembled.text, "Text.");
    }
}
