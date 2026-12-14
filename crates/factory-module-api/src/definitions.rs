//! Declarative definitions a module contributes (`definitions`): agents, composites, workflows
//! and skills, as data.
//!
//! A module writes each definition exactly as a repository writes it under `.agents/bruk/`: an
//! agent or a skill is Markdown with YAML frontmatter (`agents/<id>.md`, `skills/<id>.md`), a
//! composite or a workflow is YAML (`composites/<id>.yaml`, `workflows/<id>.yaml`). There is no
//! code in a definition, and nothing in one runs in the module: Bruk reads them into each
//! project's catalog under the namespace `<module id>/` (`acme.review-kit/security-reviewer`),
//! below the project's own definitions and its `bruk.yaml` definition packs and above Bruk's
//! built-in ones:
//!
//! `Project > definition packs > installed modules > built-in`
//!
//! So a repository always wins: an unqualified name (`security-reviewer`) the repository also
//! defines means the repository's, and the module's is reached by its qualified name.
//!
//! The manifest lists the ids ([`DefinitionsManifest`], usually from
//! [`DefinitionBundle::manifest`]), and [`Module::definitions`](crate::Module::definitions)
//! returns the definitions themselves ([`DefinitionBundle`]); the host checks that the two agree.

use std::{collections::BTreeSet, fmt};

use serde::{Deserialize, Serialize};

use crate::{ModuleError, ModuleId};

/// What a definition defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DefinitionKind {
    /// Markdown with YAML frontmatter, as `.agents/bruk/agents/<id>.md`.
    Agent,
    /// YAML, as `.agents/bruk/composites/<id>.yaml`.
    Composite,
    /// YAML, as `.agents/bruk/workflows/<id>.yaml`.
    Workflow,
    /// Markdown with YAML frontmatter, as `.agents/bruk/skills/<id>.md`.
    Skill,
}

impl DefinitionKind {
    pub const ALL: [Self; 4] = [Self::Agent, Self::Composite, Self::Workflow, Self::Skill];

    /// The kind as a word in messages (`"agent"`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Composite => "composite",
            Self::Workflow => "workflow",
            Self::Skill => "skill",
        }
    }

    /// The folder under `.agents/bruk/` a repository keeps this kind in (`"agents"`).
    pub fn folder(self) -> &'static str {
        match self {
            Self::Agent => "agents",
            Self::Composite => "composites",
            Self::Workflow => "workflows",
            Self::Skill => "skills",
        }
    }

    /// The extension of this kind's files (`"md"` or `"yaml"`).
    pub fn extension(self) -> &'static str {
        match self {
            Self::Agent | Self::Skill => "md",
            Self::Composite | Self::Workflow => "yaml",
        }
    }
}

impl fmt::Display for DefinitionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The longest definition id allowed, in bytes.
pub const MAX_DEFINITION_ID_LEN: usize = 64;

/// Whether `id` can name a definition: 1 to [`MAX_DEFINITION_ID_LEN`] bytes of ASCII lowercase
/// letters, digits, `-` and `_`, the same rule as a definition in a repository.
pub fn is_definition_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_DEFINITION_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// One definition: its id and its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DefinitionSource {
    /// The definition's id, as the file name a repository would give it without its extension
    /// (`security-reviewer`). An `id:` inside the text has to say the same.
    pub id: String,
    /// The file's text: Markdown with YAML frontmatter for an agent or a skill, YAML for a
    /// composite or a workflow.
    pub source: String,
}

impl DefinitionSource {
    pub fn new(id: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            source: source.into(),
        }
    }
}

/// The definitions a module contributes (`definitions`), which
/// [`Module::definitions`](crate::Module::definitions) returns. Since API 0.2.
///
/// Build one with [`DefinitionBundle::new`] and the `with_*` setters, usually from files kept in
/// the module's crate:
///
/// ```
/// use factory_module_api::definitions::DefinitionBundle;
///
/// let bundle = DefinitionBundle::new()
///     .with_agent(
///         "security-reviewer",
///         "---\nname: Security reviewer\nprovider: claude\n---\n\nLook for injection.\n",
///     )
///     .with_skill("threat-model", "List what an attacker controls.\n");
/// assert_eq!(bundle.manifest().agents, ["security-reviewer"]);
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct DefinitionBundle {
    pub agents: Vec<DefinitionSource>,
    pub composites: Vec<DefinitionSource>,
    pub workflows: Vec<DefinitionSource>,
    pub skills: Vec<DefinitionSource>,
}

impl DefinitionBundle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an agent: Markdown with YAML frontmatter, as `.agents/bruk/agents/<id>.md`.
    #[must_use]
    pub fn with_agent(mut self, id: impl Into<String>, source: impl Into<String>) -> Self {
        self.agents.push(DefinitionSource::new(id, source));
        self
    }

    /// Adds a composite: YAML, as `.agents/bruk/composites/<id>.yaml`.
    #[must_use]
    pub fn with_composite(mut self, id: impl Into<String>, source: impl Into<String>) -> Self {
        self.composites.push(DefinitionSource::new(id, source));
        self
    }

    /// Adds a workflow: YAML, as `.agents/bruk/workflows/<id>.yaml`.
    #[must_use]
    pub fn with_workflow(mut self, id: impl Into<String>, source: impl Into<String>) -> Self {
        self.workflows.push(DefinitionSource::new(id, source));
        self
    }

    /// Adds a skill: Markdown with YAML frontmatter, as `.agents/bruk/skills/<id>.md`.
    #[must_use]
    pub fn with_skill(mut self, id: impl Into<String>, source: impl Into<String>) -> Self {
        self.skills.push(DefinitionSource::new(id, source));
        self
    }

    /// The definitions of one kind, in the order they were added.
    pub fn of_kind(&self, kind: DefinitionKind) -> &[DefinitionSource] {
        match kind {
            DefinitionKind::Agent => &self.agents,
            DefinitionKind::Composite => &self.composites,
            DefinitionKind::Workflow => &self.workflows,
            DefinitionKind::Skill => &self.skills,
        }
    }

    /// How many definitions there are, of every kind.
    pub fn len(&self) -> usize {
        DefinitionKind::ALL
            .iter()
            .map(|kind| self.of_kind(*kind).len())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The manifest entry that lists exactly this bundle's ids, for
    /// [`ModuleManifest::with_definitions`](crate::ModuleManifest::with_definitions).
    pub fn manifest(&self) -> DefinitionsManifest {
        let ids = |sources: &[DefinitionSource]| -> Vec<String> {
            sources.iter().map(|source| source.id.clone()).collect()
        };
        DefinitionsManifest {
            agents: ids(&self.agents),
            composites: ids(&self.composites),
            workflows: ids(&self.workflows),
            skills: ids(&self.skills),
        }
    }
}

/// `definitions` in a [`ContributionManifest`](crate::ContributionManifest): the ids of the
/// definitions a module contributes, by kind. Since API 0.2.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct DefinitionsManifest {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub composites: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
}

impl DefinitionsManifest {
    pub fn new() -> Self {
        Self::default()
    }

    /// The ids of one kind.
    pub fn of_kind(&self, kind: DefinitionKind) -> &[String] {
        match kind {
            DefinitionKind::Agent => &self.agents,
            DefinitionKind::Composite => &self.composites,
            DefinitionKind::Workflow => &self.workflows,
            DefinitionKind::Skill => &self.skills,
        }
    }

    pub fn is_empty(&self) -> bool {
        DefinitionKind::ALL
            .iter()
            .all(|kind| self.of_kind(*kind).is_empty())
    }

    /// Checks that `returned`, what [`Module::definitions`](crate::Module::definitions) gave
    /// (`None` counting as no definitions), has exactly the ids listed here, each once.
    pub fn check(
        &self,
        module: &ModuleId,
        returned: Option<&DefinitionBundle>,
    ) -> Result<(), ModuleError> {
        let invalid = |message: String| Err(ModuleError::InvalidManifest { message });
        for kind in DefinitionKind::ALL {
            let mut listed: BTreeSet<&str> =
                self.of_kind(kind).iter().map(String::as_str).collect();
            if listed.len() != self.of_kind(kind).len()
                || listed.iter().any(|id| !is_definition_id(id))
            {
                return invalid(format!(
                    "module `{module}` lists an invalid or repeated {kind} id"
                ));
            }
            let mut seen = BTreeSet::new();
            for source in returned.map_or(&[][..], |bundle| bundle.of_kind(kind)) {
                let id = source.id.as_str();
                if !seen.insert(id) {
                    return invalid(format!("module `{module}` returns the {kind} `{id}` twice"));
                }
                if !listed.remove(id) {
                    return invalid(format!(
                        "module `{module}` returns the {kind} `{id}`, which its manifest doesn't list"
                    ));
                }
            }
            if let Some(missing) = listed.into_iter().next() {
                return invalid(format!(
                    "module `{module}` lists the {kind} `{missing}` but doesn't return it"
                ));
            }
        }
        Ok(())
    }
}

setters!(DefinitionsManifest {
    with_agent(agents): push String;
    with_composite(composites): push String;
    with_workflow(workflows): push String;
    with_skill(skills): push String;
});

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle() -> DefinitionBundle {
        DefinitionBundle::new()
            .with_agent(
                "security-reviewer",
                "---\nprovider: claude\n---\n\nReview.\n",
            )
            .with_composite(
                "two-model-review",
                "id: two-model-review\nmeta: {bruk: {name: Two}}\ninitial: done\nstates: {done: {type: final}}\n",
            )
            .with_skill("threat-model", "List what an attacker controls.\n")
    }

    fn module() -> ModuleId {
        ModuleId::from_static("acme.review-kit")
    }

    #[test]
    fn a_bundle_lists_its_ids_by_kind() {
        let bundle = bundle();
        assert_eq!(bundle.len(), 3);
        assert!(!bundle.is_empty());
        assert!(DefinitionBundle::new().is_empty());
        let manifest = bundle.manifest();
        assert_eq!(manifest.agents, ["security-reviewer"]);
        assert_eq!(manifest.composites, ["two-model-review"]);
        assert!(manifest.workflows.is_empty());
        assert_eq!(manifest.of_kind(DefinitionKind::Skill), ["threat-model"]);
        assert_eq!(
            manifest,
            DefinitionsManifest::new()
                .with_agent("security-reviewer")
                .with_composite("two-model-review")
                .with_skill("threat-model")
        );
        manifest.check(&module(), Some(&bundle)).unwrap();
    }

    #[test]
    fn the_check_finds_ids_listed_or_returned_on_one_side_only() {
        let manifest = bundle().manifest();
        let err = manifest.check(&module(), None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "module `acme.review-kit` lists the agent `security-reviewer` but doesn't return it"
        );

        let extra = bundle().with_workflow("deploy", "id: deploy\n");
        assert_eq!(
            manifest
                .check(&module(), Some(&extra))
                .unwrap_err()
                .to_string(),
            "module `acme.review-kit` returns the workflow `deploy`, which its manifest doesn't list"
        );

        let twice = bundle().with_skill("threat-model", "Again.\n");
        assert_eq!(
            manifest
                .check(&module(), Some(&twice))
                .unwrap_err()
                .to_string(),
            "module `acme.review-kit` returns the skill `threat-model` twice"
        );

        // No definitions on either side is fine, whether the module says `None` or an empty bundle.
        let none = DefinitionsManifest::new();
        none.check(&module(), None).unwrap();
        none.check(&module(), Some(&DefinitionBundle::new()))
            .unwrap();
    }

    #[test]
    fn definition_ids_follow_the_repository_rule() {
        for id in ["reviewer", "two-model-review", "a_b", "0day"] {
            assert!(is_definition_id(id), "{id}");
        }
        let long = "a".repeat(MAX_DEFINITION_ID_LEN + 1);
        for id in [
            "",
            "Reviewer",
            "acme/reviewer",
            "a.b",
            "../x",
            long.as_str(),
        ] {
            assert!(!is_definition_id(id), "{id}");
        }
    }

    #[test]
    fn kinds_name_their_folder_and_extension() {
        let named: Vec<(&str, &str, &str)> = DefinitionKind::ALL
            .iter()
            .map(|kind| (kind.name(), kind.folder(), kind.extension()))
            .collect();
        assert_eq!(
            named,
            [
                ("agent", "agents", "md"),
                ("composite", "composites", "yaml"),
                ("workflow", "workflows", "yaml"),
                ("skill", "skills", "md"),
            ]
        );
    }

    #[test]
    fn bundles_and_manifests_round_trip_through_json() {
        let bundle = bundle();
        let json = serde_json::to_value(&bundle).unwrap();
        assert_eq!(json["agents"][0]["id"], "security-reviewer");
        let back: DefinitionBundle = serde_json::from_value(json).unwrap();
        assert_eq!(back, bundle);

        let manifest = serde_json::to_value(bundle.manifest()).unwrap();
        assert_eq!(
            manifest,
            serde_json::json!({
                "agents": ["security-reviewer"],
                "composites": ["two-model-review"],
                "skills": ["threat-model"],
            })
        );
    }
}
