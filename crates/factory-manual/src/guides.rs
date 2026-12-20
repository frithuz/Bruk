//! Guides that installed modules add under *Modules*, beside the bundled pages.
//!
//! A guide page has the ID `module:<module>/<page>` and the reference
//! `bruk://module-manual/<module>/<page>`, optionally with `#<heading>`. Neither can name a
//! bundled page, including the bundled `bruk://manual/modules/...` pages, and two modules can
//! both have a `setup` page. References depend only on the two IDs, so they keep working when
//! a module is updated without removing that page.
use std::{collections::BTreeMap, sync::OnceLock};

use crate::{
    Link, PAGES, Page, citation, links, parse,
    search::{self, Entry, Hit},
    split, target,
};

/// The reference namespace for module guides.
pub const MODULE_SCHEME: &str = "bruk://module-manual/";
const PAGE_PREFIX: &str = "module:";
pub const MAX_PAGE_BYTES: usize = 128 * 1024;

/// The module that added a page, as the reader and search results name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contributor {
    pub id: String,
    pub name: String,
}

/// What a host read from one installed module. The first page is the landing page.
#[derive(Clone, Debug)]
pub struct Guide {
    pub module: String,
    pub name: String,
    pub pages: Vec<GuidePage>,
}

#[derive(Clone, Debug)]
pub struct GuidePage {
    /// Unique within the module.
    pub id: String,
    /// The file's path inside the package, which relative links resolve against.
    pub path: String,
    pub markdown: String,
}

/// A contribution Bruk left out. The bundled manual and other guides still work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub module: String,
    pub reason: String,
}

/// The bundled manual plus the guides of the modules installed when it was built.
#[derive(Default)]
pub struct Catalog {
    guides: Vec<Page>,
    index: OnceLock<Vec<Entry>>,
    problems: Vec<Problem>,
}

impl Catalog {
    /// Add each valid guide, in module ID order. Report the rest without adding any of their pages.
    pub fn new(guides: impl IntoIterator<Item = Guide>) -> Self {
        let mut catalog = Self::default();
        let mut by_module = BTreeMap::new();
        for guide in guides {
            if by_module.contains_key(&guide.module) {
                catalog.problem(&guide.module, "is installed more than once".into());
            } else {
                by_module.insert(guide.module.clone(), guide);
            }
        }
        for (module, guide) in by_module {
            match build(guide) {
                Ok(pages) => catalog.guides.extend(pages),
                Err(reason) => catalog.problem(&module, reason),
            }
        }
        catalog
    }

    /// Report a module whose guide couldn't be read, for example a broken package.
    pub fn problem(&mut self, module: &str, reason: String) {
        self.problems.push(Problem {
            module: module.to_owned(),
            reason,
        });
    }

    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    /// Guide pages, each landing page followed by its child pages.
    pub fn guides(&self) -> &[Page] {
        &self.guides
    }

    /// The landing page of each contributing module, in module ID order.
    pub fn modules(&self) -> impl Iterator<Item = &Page> + '_ {
        self.guides
            .iter()
            .filter(|p| p.parent.as_deref() == Some("index"))
    }

    /// Bundled pages in directory order, then guide pages.
    pub fn pages(&self) -> impl Iterator<Item = &Page> + '_ {
        PAGES.iter().chain(self.guides.iter())
    }

    pub fn page(&self, id: &str) -> Option<&Page> {
        if id.starts_with(PAGE_PREFIX) {
            self.guides.iter().find(|p| p.id == id)
        } else {
            crate::page(id)
        }
    }

    /// Child pages, including each module's landing page under the index.
    pub fn children(&self, page: &Page) -> Vec<&Page> {
        let id = &page.id;
        self.pages()
            .filter(|p| p.parent.as_ref() == Some(id))
            .collect()
    }

    /// A bundled or guide page, optionally at a heading.
    pub fn citation(&self, uri: &str) -> Option<Link<'_>> {
        let Some(rest) = uri.strip_prefix(MODULE_SCHEME) else {
            return citation(uri);
        };
        let (id, fragment) = split(rest);
        target(self.page(&format!("{PAGE_PREFIX}{id}")), fragment)
    }

    pub fn resolve(&self, page: &Page, link: &str) -> Link<'_> {
        if page.module.is_none() || link.starts_with("bruk://") {
            return if link.starts_with(MODULE_SCHEME) {
                self.citation(link).unwrap_or(Link::Broken)
            } else {
                page.resolve(link)
            };
        }
        if link.starts_with("https://") || link.starts_with("http://") {
            return Link::Web;
        }
        let (path, fragment) = split(link);
        let Some(file) = links::relative(&page.source, path) else {
            return Link::Broken;
        };
        let sibling = self
            .guides
            .iter()
            .find(|p| p.module == page.module && p.source == file);
        target(sibling, fragment).unwrap_or(Link::Broken)
    }

    /// Search the bundled manual and every guide. Bundled results come first on equal scores.
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit<'_>> {
        // Reading and listing pages in bruk-help don't need a full-text index.
        let index = self.index.get_or_init(|| {
            self.guides
                .iter()
                .enumerate()
                .flat_map(search::entries)
                .collect()
        });
        search::rank(
            search::indexed(&PAGES, &search::INDEX).chain(search::indexed(&self.guides, index)),
            query,
            limit,
        )
    }
}

/// The ID of a guide page as list_docs and read_docs use it.
pub fn page_id(module: &str, page: &str) -> String {
    format!("{PAGE_PREFIX}{module}/{page}")
}

fn build(guide: Guide) -> Result<Vec<Page>, String> {
    let module = guide.module.as_str();
    if module.is_empty() || module.contains(['/', '#', ':']) || module.chars().any(char::is_control)
    {
        return Err("has an invalid module ID".into());
    }
    if guide.name.trim().is_empty() || guide.name.chars().any(char::is_control) {
        return Err("needs a single-line module name".into());
    }
    let Some(landing) = guide.pages.first() else {
        return Err("lists no pages".into());
    };
    let landing = page_id(module, &landing.id);
    let mut parsed = Vec::new();
    for page in guide.pages {
        let fail = |reason: String| format!("page `{}` ({}) {reason}", page.id, page.path);
        if page.id.is_empty() || page.id.contains(['/', '#', ':']) {
            return Err(fail("has an invalid page ID".into()));
        }
        if parsed.iter().any(|(p, _): &(GuidePage, _)| p.id == page.id) {
            return Err(fail("is listed more than once".into()));
        }
        if page.markdown.len() > MAX_PAGE_BYTES {
            return Err(fail("exceeds 128 KiB".into()));
        }
        let content = parse::parse(&page.markdown).map_err(fail)?;
        if content.headings.is_empty() {
            return Err(fail("needs a heading, such as `# Title`".into()));
        }
        parsed.push((page, content));
    }
    // Check links before adding anything, so a broken guide adds no pages at all.
    for (page, content) in &parsed {
        for link in &content.links {
            if !valid_link(module, page, link, &parsed) {
                return Err(format!(
                    "page `{}` ({}) has a broken link: {link}",
                    page.id, page.path
                ));
            }
        }
    }
    let contributor = Contributor {
        id: module.to_owned(),
        name: guide.name.clone(),
    };
    Ok(parsed
        .into_iter()
        .map(|(page, content)| {
            let id = page_id(module, &page.id);
            let parent = if id == landing {
                "index".to_owned()
            } else {
                landing.clone()
            };
            Page {
                uri: format!("{MODULE_SCHEME}{module}/{}", page.id),
                id,
                parent: Some(parent),
                title: content.headings[0].text.clone(),
                source: page.path,
                markdown: page.markdown.into(),
                module: Some(contributor.clone()),
                headings: content.headings,
                links: content.links,
                fences: content.fences,
            }
        })
        .collect())
}

fn valid_link(
    module: &str,
    page: &GuidePage,
    link: &str,
    pages: &[(GuidePage, parse::Parsed)],
) -> bool {
    if link.starts_with("bruk://manual/") {
        return citation(link).is_some();
    }
    if let Some(rest) = link.strip_prefix(MODULE_SCHEME) {
        let (path, fragment) = split(rest);
        let Some((owner, id)) = path.split_once('/') else {
            return false;
        };
        // Another module's guide might not be installed. Check the URI
        // format in all cases and the destination for this guide.
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && s.bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
        };
        return valid(owner)
            && valid(id)
            && !id.contains('.')
            && fragment.is_none_or(|f| {
                !f.is_empty()
                    && f.chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
            })
            && (owner != module
                || pages.iter().any(|(p, content)| {
                    p.id == id
                        && fragment.is_none_or(|f| content.headings.iter().any(|h| h.id == f))
                }));
    }
    if link.starts_with("https://") || link.starts_with("http://") {
        return true;
    }
    let (path, fragment) = split(link);
    let Some(file) = links::relative(&page.path, path) else {
        return false;
    };
    pages.iter().any(|(p, content)| {
        p.path == file && fragment.is_none_or(|id| content.headings.iter().any(|h| h.id == id))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guide(module: &str, pages: &[(&str, &str, &str)]) -> Guide {
        Guide {
            module: module.into(),
            name: format!("{module} module"),
            pages: pages
                .iter()
                .map(|(id, path, markdown)| GuidePage {
                    id: (*id).into(),
                    path: (*path).into(),
                    markdown: (*markdown).into(),
                })
                .collect(),
        }
    }

    const OVERVIEW: &str =
        "# Tracker\n\nStart with [setup](setup.md#token) or the [manual](bruk://manual/index).\n";
    const SETUP: &str = "# Setup\n\n## Token {#token}\n\nPaste a florbix token.\n";

    #[test]
    fn guides_are_scoped_navigable_and_searchable() {
        let catalog = Catalog::new([
            guide(
                "acme.tracker",
                &[
                    ("overview", "docs/overview.md", OVERVIEW),
                    ("setup", "docs/setup.md", SETUP),
                ],
            ),
            guide(
                "acme.paper",
                &[("setup", "setup.md", "# Paper\n\nPaper florbix.\n")],
            ),
        ]);
        assert!(catalog.problems().is_empty(), "{:?}", catalog.problems());
        let index = catalog.page("index").unwrap();
        let landing = catalog
            .children(index)
            .into_iter()
            .filter(|p| p.module.is_some())
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            landing,
            ["module:acme.paper/setup", "module:acme.tracker/overview"]
        );
        let overview = catalog.page("module:acme.tracker/overview").unwrap();
        assert_eq!(
            overview.module.as_ref().unwrap().name,
            "acme.tracker module"
        );
        let Link::Manual(setup, Some(token)) = catalog.resolve(overview, "setup.md#token") else {
            panic!("relative link");
        };
        assert_eq!(setup.uri, "bruk://module-manual/acme.tracker/setup");
        assert!(matches!(
            catalog.resolve(overview, "bruk://manual/index"),
            Link::Manual(p, None) if p.id == "index"
        ));
        let reference = setup.reference(Some(&token.id)).unwrap();
        assert!(matches!(
            catalog.citation(&reference),
            Some(Link::Manual(p, Some(h))) if p.id == setup.id && h.id == "token"
        ));
        let hits = catalog.search("florbix", 5);
        let mut found = hits
            .iter()
            .map(|h| (h.page.id.as_str(), h.heading.id.as_str()))
            .collect::<Vec<_>>();
        found.sort();
        assert_eq!(
            found,
            [
                ("module:acme.paper/setup", "paper"),
                ("module:acme.tracker/setup", "token")
            ]
        );
        assert!(
            catalog
                .citation("bruk://module-manual/acme.tracker/gone")
                .is_none()
        );
        assert!(crate::page(&setup.id).is_none());
        // The same reference resolves after rebuilding the catalog.
        let again = Catalog::new([guide(
            "acme.tracker",
            &[
                ("overview", "docs/overview.md", OVERVIEW),
                ("setup", "docs/setup.md", SETUP),
            ],
        )]);
        assert_eq!(again.page(&setup.id).unwrap().uri, setup.uri);
    }

    #[test]
    fn a_broken_guide_is_reported_and_adds_no_pages() {
        for (pages, reason) in [
            (
                vec![("a", "a.md", "# A\n\n[gone](missing.md)\n")],
                "broken link",
            ),
            (
                vec![("a", "a.md", "# A\n\n[out](../x.md)\n")],
                "broken link",
            ),
            (
                vec![("a", "a.md", "# A\n\n[x](a.md#nope)\n")],
                "broken link",
            ),
            (vec![("a", "a.md", "No heading.\n")], "heading"),
            (vec![("a", "a.md", "# A\n## A\n")], "duplicate"),
            (
                vec![("a", "a.md", "# A\n"), ("a", "b.md", "# B\n")],
                "more than once",
            ),
        ] {
            let catalog = Catalog::new([
                guide("acme.broken", &pages),
                guide("acme.fine", &[("setup", "setup.md", SETUP)]),
            ]);
            assert_eq!(catalog.problems().len(), 1);
            assert!(
                catalog.problems()[0].reason.contains(reason),
                "{:?}",
                catalog.problems()
            );
            assert_eq!(
                catalog
                    .guides()
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>(),
                ["module:acme.fine/setup"]
            );
        }
    }
}
