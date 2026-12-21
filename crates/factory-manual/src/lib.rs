//! Bruk's bundled manual, and the guides installed modules add to it ([`Catalog`]).
//! All ranges refer to original Markdown bytes.
mod guides;
mod links;
mod parse;
pub use guides::{Catalog, Contributor, Guide, GuidePage, MAX_PAGE_BYTES, MODULE_SCHEME, Problem};
pub use parse::Heading;
use std::{borrow::Cow, ops::Range, sync::LazyLock};

#[derive(Debug)]
pub struct Page {
    pub id: String,
    pub source: String,
    pub title: String,
    pub uri: String,
    pub parent: Option<String>,
    pub module: Option<Contributor>,
    pub markdown: Cow<'static, str>,
    pub headings: Vec<Heading>,
    pub links: Vec<String>,
    pub fences: Vec<(String, Range<usize>)>,
}
// Precomputed at build time. Only the metadata needs converting to the
// same owned representation as removable guide pages. Markdown stays in the binary.
struct Bundled {
    id: &'static str,
    source: &'static str,
    parent: Option<&'static str>,
    markdown: &'static str,
    headings: &'static [Heading<&'static str>],
    links: &'static [&'static str],
    fences: &'static [(&'static str, Range<usize>)],
}
include!(concat!(env!("OUT_DIR"), "/manual.rs"));

pub static PAGES: LazyLock<Vec<Page>> = LazyLock::new(|| {
    BUNDLED
        .iter()
        .map(|p| Page {
            id: p.id.into(),
            source: p.source.into(),
            title: p.headings[0].text.into(),
            uri: format!("bruk://manual/{}", p.id),
            parent: p.parent.map(String::from),
            module: None,
            markdown: Cow::Borrowed(p.markdown),
            headings: p
                .headings
                .iter()
                .map(|h| Heading {
                    text: h.text.into(),
                    id: h.id.into(),
                    level: h.level,
                    attribute: h.attribute.clone(),
                    own: h.own.clone(),
                    section: h.section.clone(),
                })
                .collect(),
            links: p.links.iter().map(|&link| link.into()).collect(),
            fences: p
                .fences
                .iter()
                .map(|(lang, range)| ((*lang).into(), range.clone()))
                .collect(),
        })
        .collect()
});

pub fn page(id: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.id == id)
}

impl Page {
    /// Hide explicit ID markup in the reader and search excerpts. Keep the
    /// original Markdown and its byte ranges intact for MCP and code fences.
    pub fn display_markdown(&self, heading: &Heading) -> Cow<'_, str> {
        let own = heading.own.clone();
        if let Some(id) = &heading.attribute {
            return Cow::Owned(format!(
                "{}{}",
                &self.markdown[own.start..id.start],
                &self.markdown[id.end..own.end]
            ));
        }
        Cow::Borrowed(&self.markdown[own])
    }
    /// Bundled child pages. Use [`Catalog::children`] to include module guides.
    pub fn children(&self) -> impl Iterator<Item = &'static Page> + '_ {
        PAGES.iter().filter(|p| p.parent.as_ref() == Some(&self.id))
    }
    pub fn heading(&self, id: &str) -> Option<&Heading> {
        self.headings.iter().find(|h| h.id == id)
    }
    /// A shareable manual URI, optionally pointing at a heading on this page.
    pub fn reference(&self, section: Option<&str>) -> Option<String> {
        Some(match section {
            Some(id) => format!("{}#{}", self.uri, self.heading(id)?.id),
            None => self.uri.to_owned(),
        })
    }
    pub fn section(&self, id: &str) -> Option<&str> {
        Some(&self.markdown[self.heading(id)?.section.clone()])
    }
    pub fn context(&self, offset: usize) -> Vec<&Heading> {
        self.headings
            .iter()
            .filter(|h| h.section.contains(&offset))
            .collect()
    }
    /// Resolve a link on a bundled page. Use [`Catalog::resolve`] to include module guides.
    pub fn resolve(&self, link: &str) -> Link<'static> {
        if link.starts_with("bruk://") {
            return citation(link).unwrap_or(Link::Broken);
        }
        if link.starts_with("https://") || link.starts_with("http://") {
            return Link::Web;
        }
        let (path, fragment) = split(link);
        let Some(file) = links::relative(&self.source, path) else {
            return Link::Repository;
        };
        target(PAGES.iter().find(|p| p.source == file), fragment).unwrap_or(Link::Broken)
    }
}
#[derive(Debug)]
pub enum Link<'a> {
    Manual(&'a Page, Option<&'a Heading>),
    Web,
    Repository,
    Broken,
}
fn split(link: &str) -> (&str, Option<&str>) {
    link.split_once('#')
        .map(|(p, h)| (p, Some(h)))
        .unwrap_or((link, None))
}
fn target<'a>(p: Option<&'a Page>, fragment: Option<&str>) -> Option<Link<'a>> {
    let p = p?;
    Some(Link::Manual(
        p,
        match fragment {
            None => None,
            Some(id) => Some(p.heading(id)?),
        },
    ))
}
/// A bundled page or heading. Use [`Catalog::citation`] to include module guides.
pub fn citation(uri: &str) -> Option<Link<'static>> {
    let (id, fragment) = split(uri.strip_prefix("bruk://manual/")?);
    target(page(id), fragment)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog() {
        use pulldown_cmark::{Event, Options, Parser, Tag};

        let index = page("index").unwrap();
        // Read the first link to each top-level page from the Markdown,
        // independently of the generated catalog's traversal order.
        let mut direct = Vec::new();
        for event in Parser::new_ext(&index.markdown, Options::ENABLE_TABLES) {
            if let Event::Start(Tag::Link { dest_url, .. }) = event
                && let Link::Manual(target, _) = index.resolve(&dest_url)
                && target.id != index.id
                && !target.id.contains('/')
                && !direct.contains(&target.id.as_str())
            {
                direct.push(target.id.as_str());
            }
        }
        assert_eq!(
            index.children().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            direct
        );
        assert_eq!(
            page("modules/agent-providers").unwrap().children().count(),
            4
        );
        assert!(matches!(
            index.resolve("../docs/README.md"),
            Link::Repository
        ));
        assert!(matches!(index.resolve("none.md"), Link::Broken));
        assert!(matches!(
            index.resolve("#using-bruk"),
            Link::Manual(_, Some(_))
        ));
        for p in PAGES.iter() {
            assert!(!p.source.contains("AGENTS"));
            assert_eq!(
                p.markdown,
                std::fs::read_to_string(format!("../../man/{}", p.source)).unwrap()
            );
            for link in &p.links {
                assert!(!matches!(p.resolve(link), Link::Broken), "{link}");
            }
            for h in &p.headings {
                assert!(
                    matches!(citation(&p.reference(Some(&h.id)).unwrap()),Some(Link::Manual(page,Some(s))) if s.id==h.id&&page.id==p.id)
                );
            }
        }
    }
    #[test]
    fn ranges() {
        let s = "# Å\n\n## A\n```yaml\n# ignored\n```\n### A {#a-1}\n🙂\n## B\n";
        let p = parse::parse(s).unwrap();
        assert_eq!(&s[p.fences[0].1.clone()], "# ignored\n");
        assert_eq!(p.headings.len(), 4);
        assert_eq!(p.headings[2].id, "a-1");
        assert_eq!(&s[p.headings[2].attribute.clone().unwrap()], " {#a-1}");
        assert_eq!(&s[p.headings[2].section.clone()], "### A {#a-1}\n🙂\n");
        assert_eq!(p.headings[1].section.end, p.headings[3].own.start);
        assert_eq!(p.headings[1].own.end, p.headings[2].own.start);
    }

    #[test]
    fn inserted_headings_cannot_take_over_a_published_reference() {
        let id = "approval-and-waiting-cycles";
        let Some(Link::Manual(page, Some(heading))) =
            citation("bruk://manual/workflows/statecharts#approval-and-waiting-cycles")
        else {
            panic!("missing approval citation");
        };
        assert!(page.section(&heading.id).unwrap().contains("id: revision"));
        let insert = |name: &str| {
            let mut markdown = page.markdown.to_string();
            markdown.insert_str(
                heading.own.start,
                &format!("## {name}\n\nIntroduction.\n\n"),
            );
            markdown
        };
        for title in [
            "Approval and waiting cycles",
            "Approval and waiting cycles!",
            "APPROVAL AND WAITING CYCLES",
            "Other {#approval-and-waiting-cycles}",
        ] {
            let error = parse::parse(&insert(title)).unwrap_err();
            assert!(
                error.contains(id)
                    && error.contains("Approval and waiting cycles")
                    && error.contains("{#distinct-id}"),
                "{error}"
            );
        }
        let markdown = insert("Approval and waiting cycles {#introduction}");
        let parsed = parse::parse(&markdown).unwrap();
        for (anchor, marker) in [(id, "id: revision"), ("introduction", "Introduction.")] {
            let h = parsed.headings.iter().find(|h| h.id == anchor).unwrap();
            assert_eq!(h.text, "Approval and waiting cycles");
            assert!(markdown[h.section.clone()].contains(marker), "{anchor}");
        }
    }
}
mod search;
pub use search::{Hit, search};
