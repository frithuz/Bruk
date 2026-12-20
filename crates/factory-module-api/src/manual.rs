//! Help a module adds to Bruk's manual (`manual`): one page or a guide of several, written in
//! Markdown and shipped inside the package. Bruk reads the files itself, offline, and never
//! launches the module to show them in Help › Documentation or bruk-help.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The most pages one module can add.
pub const MAX_PAGES: usize = 100;
/// The longest page path, in bytes.
pub const MAX_PATH_LEN: usize = 512;
/// The longest page ID.
pub const MAX_PAGE_ID_LEN: usize = 64;

/// The module's pages, in order. The first is the landing page Bruk opens from the manual's
/// contents; the others are its child pages, in the order listed. A single page opens directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ManualContribution {
    pub pages: Vec<ManualPage>,
}

impl ManualContribution {
    pub fn new(pages: impl IntoIterator<Item = ManualPage>) -> Self {
        Self {
            pages: pages.into_iter().collect(),
        }
    }

    /// The first problem, naming the page ID or path at fault.
    pub fn problem(&self) -> Option<(String, String)> {
        if self.pages.is_empty() {
            return Some((String::new(), "lists no pages".into()));
        }
        if self.pages.len() > MAX_PAGES {
            return Some((String::new(), format!("lists more than {MAX_PAGES} pages")));
        }
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for page in &self.pages {
            let reason = if !is_page_id(&page.id) {
                format!(
                    "has the page ID `{}`, which isn't 1–{MAX_PAGE_ID_LEN} lowercase letters, digits, '-' or '_'",
                    page.id
                )
            } else if !ids.insert(page.id.as_str()) {
                format!("lists the page ID `{}` more than once", page.id)
            } else if !is_page_path(&page.path) {
                format!(
                    "has the path `{}`, which isn't a relative path to a Markdown (.md) file inside the package",
                    page.path
                )
            } else if !paths.insert(page.path.as_str()) {
                format!("lists the path `{}` more than once", page.path)
            } else {
                continue;
            };
            return Some((page.id.clone(), reason));
        }
        None
    }
}

/// One Markdown file in the package and the stable ID its references use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ManualPage {
    /// Unique within the module (`setup`). Two modules can use the same ID.
    pub id: String,
    /// Relative to the package directory, with `/` separators (`docs/setup.md`).
    pub path: String,
}

impl ManualPage {
    pub fn new(id: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            path: path.into(),
        }
    }
}

pub fn is_page_id(id: &str) -> bool {
    id.len() <= MAX_PAGE_ID_LEN
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
}

/// A lexical check only. Hosts still refuse links and other non-regular files when reading.
pub fn is_page_path(path: &str) -> bool {
    path.len() <= MAX_PATH_LEN
        && path.ends_with(".md")
        && !path.contains(['\\', ':', '\0'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

#[cfg(test)]
mod tests {
    use crate::{ContributionManifest, ModuleId, ModuleManifest};

    /// The examples in the module author guide are valid declarations.
    #[test]
    fn the_author_guide_examples_validate() {
        let guide = include_str!("../../../man/modules/manual.md");
        let examples = guide
            .split("```json\n")
            .skip(1)
            .filter_map(|tail| tail.split("```").next())
            .filter(|code| code.contains("\"manual\""))
            .collect::<Vec<_>>();
        assert_eq!(examples.len(), 2);
        for code in examples {
            let contributions: ContributionManifest = serde_json::from_str(code).unwrap();
            ModuleManifest::new(ModuleId::new("acme.tracker").unwrap(), "Tracker", "1.0.0")
                .with_contributions(contributions)
                .validate()
                .unwrap();
        }
    }
}
