//! Where a step is in its workflow (BRUK-164): the ids of the blocks it is in and its own, which
//! every event the runner sends about a step carries beside the step's number in the run, so the
//! graph, the diagram and a run's history can tell a step's place from the order steps started in.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Where a step is in its workflow: the ids of the blocks it is in, outermost first, then its own,
/// written with `/` between them (`fix_loop/run_tests`). A composite's steps are under the id of
/// the composite step that uses it (`review/look`), so a composite used twice gives its steps two
/// paths. An `on_failure:` handler's steps are beside the step or block they handle, in the same
/// block (BRUK-170): a handler on `fix_loop` gives `report`, not `fix_loop/report`, and one on
/// `review/look` gives `review/note`. A loop's attempts aren't part of it:
/// a step has the same path in every attempt, and the events that say which attempt carry it
/// beside the path. Empty, it is the workflow itself.
///
/// Saved and read as its text, which step ids can't make ambiguous: an id is an identifier, with
/// no `/` in it.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodePath(Vec<String>);

impl NodePath {
    /// The workflow itself, which its top-level steps are in.
    pub fn new() -> Self {
        Self::default()
    }

    /// The path of the step `id` in the block this path names.
    pub fn child(&self, id: &str) -> Self {
        let mut path = self.clone();
        path.push(id);
        path
    }

    /// Goes into the block (or the step) `id`.
    pub fn push(&mut self, id: &str) {
        self.0.push(id.to_owned());
    }

    /// Comes out of the block (or the step) it went into last, and gives its id; `None` at the
    /// workflow itself.
    pub fn pop(&mut self) -> Option<String> {
        self.0.pop()
    }

    /// The ids it goes through, outermost first, the step's own last.
    pub fn ids(&self) -> &[String] {
        &self.0
    }

    /// The step's own id; `None` for the workflow itself.
    pub fn id(&self) -> Option<&str> {
        self.0.last().map(String::as_str)
    }

    /// Whether it is the workflow itself, as a path saved before Bruk kept paths reads.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether it is in the block `block`, at any depth: `fix/test` is in `fix`, and no path is
    /// in itself.
    pub fn is_within(&self, block: &NodePath) -> bool {
        self.0.len() > block.0.len() && self.0.starts_with(&block.0)
    }
}

impl fmt::Display for NodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("/"))
    }
}

/// Text that isn't a node path: one of its ids is empty (`fix//check`).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("'{0}' isn't a step's place in a workflow: one of its ids is empty")]
pub struct InvalidNodePath(String);

impl FromStr for NodePath {
    type Err = InvalidNodePath;

    /// Reads a path as [`NodePath`]'s `Display` writes it; empty text is the workflow itself.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.is_empty() {
            return Ok(Self::new());
        }
        let ids: Vec<String> = text.split('/').map(str::to_owned).collect();
        if ids.iter().any(String::is_empty) {
            return Err(InvalidNodePath(text.to_owned()));
        }
        Ok(Self(ids))
    }
}

impl Serialize for NodePath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for NodePath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_the_blocks_a_step_is_in_then_the_step() {
        let mut path = NodePath::new();
        assert!(path.is_empty());
        assert_eq!(path.id(), None);
        assert_eq!(path.to_string(), "");

        path.push("fix_loop");
        let step = path.child("run_tests");
        assert_eq!(step.to_string(), "fix_loop/run_tests");
        assert_eq!(step.ids(), ["fix_loop", "run_tests"]);
        assert_eq!(step.id(), Some("run_tests"));
        // The block's own path doesn't change when a step's is made from it.
        assert_eq!(path.to_string(), "fix_loop");

        assert_eq!(path.pop().as_deref(), Some("fix_loop"));
        assert!(path.is_empty());
        assert_eq!(path.pop(), None);
    }

    #[test]
    fn a_path_is_within_the_blocks_it_names_and_not_within_itself() {
        let path = |text: &str| text.parse::<NodePath>().unwrap();
        assert!(path("fix/test").is_within(&path("fix")));
        assert!(path("review/again/look").is_within(&path("review")));
        assert!(path("review/again/look").is_within(&path("review/again")));
        assert!(path("plan").is_within(&NodePath::new()));
        assert!(!path("fix").is_within(&path("fix")));
        assert!(!path("fix").is_within(&path("fix/test")));
        assert!(!path("fixes/test").is_within(&path("fix")));
        assert!(!NodePath::new().is_within(&NodePath::new()));
    }

    #[test]
    fn a_path_reads_back_from_its_text() {
        for text in ["", "plan", "review/look", "fix_loop/review/again/look"] {
            let path: NodePath = text.parse().unwrap();
            assert_eq!(path.to_string(), text);
        }
        assert_eq!(
            "fix//check".parse::<NodePath>(),
            Err(InvalidNodePath("fix//check".to_owned()))
        );
        assert!("/check".parse::<NodePath>().is_err());
        assert!("fix/".parse::<NodePath>().is_err());
    }

    #[test]
    fn a_path_is_saved_as_its_text() {
        let path: NodePath = "fix/rescue".parse().unwrap();
        let saved = serde_json::to_string(&path).unwrap();
        assert_eq!(saved, "\"fix/rescue\"");
        assert_eq!(serde_json::from_str::<NodePath>(&saved).unwrap(), path);
        assert_eq!(
            serde_json::from_str::<NodePath>("\"\"").unwrap(),
            NodePath::new()
        );
        assert!(serde_json::from_str::<NodePath>("\"fix//rescue\"").is_err());
    }
}
