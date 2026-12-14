//! Bruk's bundled manual. All ranges refer to original Markdown bytes.
mod links;
#[cfg(test)]
mod parse;
use std::{borrow::Cow, ops::Range};

#[derive(Debug)]
pub struct Heading {
    pub text: &'static str,
    pub id: &'static str,
    attribute: Option<Range<usize>>,
    pub level: u8,
    pub own: Range<usize>,
    pub section: Range<usize>,
}
#[derive(Debug)]
pub struct Page {
    pub id: &'static str,
    pub source: &'static str,
    pub title: &'static str,
    pub uri: &'static str,
    pub parent: Option<&'static str>,
    pub markdown: &'static str,
    pub headings: &'static [Heading],
    pub links: &'static [&'static str],
    pub fences: &'static [(&'static str, Range<usize>)],
}
include!(concat!(env!("OUT_DIR"), "/manual.rs"));

pub fn page(id: &str) -> Option<&'static Page> {
    PAGES.iter().find(|p| p.id == id)
}

impl Page {
    /// Hide explicit ID markup in the reader and search excerpts. Keep the
    /// original Markdown and its byte ranges intact for MCP and code fences.
    pub fn display_markdown(&self, heading: &Heading) -> Cow<'static, str> {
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
    pub fn children(&self) -> impl Iterator<Item = &'static Page> {
        PAGES.iter().filter(|p| p.parent == Some(self.id))
    }
    pub fn heading(&self, id: &str) -> Option<&'static Heading> {
        self.headings.iter().find(|h| h.id == id)
    }
    /// A shareable manual URI, optionally pointing at a heading on this page.
    pub fn reference(&self, section: Option<&str>) -> Option<String> {
        Some(match section {
            Some(id) => format!("{}#{}", self.uri, self.heading(id)?.id),
            None => self.uri.to_owned(),
        })
    }
    pub fn section(&self, id: &str) -> Option<&'static str> {
        Some(&self.markdown[self.heading(id)?.section.clone()])
    }
    pub fn context(&self, offset: usize) -> Vec<&'static Heading> {
        self.headings
            .iter()
            .filter(|h| h.section.contains(&offset))
            .collect()
    }
    pub fn resolve(&self, link: &str) -> Link {
        if link.starts_with("bruk://") {
            return citation(link).unwrap_or(Link::Broken);
        }
        if link.starts_with("https://") || link.starts_with("http://") {
            return Link::Web;
        }
        let (path, fragment) = split(link);
        let Some(file) = links::relative(self.source, path) else {
            return Link::Repository;
        };
        target(PAGES.iter().find(|p| p.source == file), fragment).unwrap_or(Link::Broken)
    }
}
#[derive(Debug)]
pub enum Link {
    Manual(&'static Page, Option<&'static Heading>),
    Web,
    Repository,
    Broken,
}
fn split(link: &str) -> (&str, Option<&str>) {
    link.split_once('#')
        .map(|(p, h)| (p, Some(h)))
        .unwrap_or((link, None))
}
fn target(p: Option<&'static Page>, fragment: Option<&str>) -> Option<Link> {
    let p = p?;
    Some(Link::Manual(
        p,
        match fragment {
            None => None,
            Some(id) => Some(p.heading(id)?),
        },
    ))
}
pub fn citation(uri: &str) -> Option<Link> {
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
        for event in Parser::new_ext(index.markdown, Options::ENABLE_TABLES) {
            if let Event::Start(Tag::Link { dest_url, .. }) = event
                && let Link::Manual(target, _) = index.resolve(&dest_url)
                && target.id != index.id
                && !target.id.contains('/')
                && !direct.contains(&target.id)
            {
                direct.push(target.id);
            }
        }
        assert_eq!(index.children().map(|p| p.id).collect::<Vec<_>>(), direct);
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
        for p in PAGES {
            assert!(!p.source.contains("AGENTS"));
            assert_eq!(
                p.markdown,
                std::fs::read_to_string(format!("../../man/{}", p.source)).unwrap()
            );
            for link in p.links {
                assert!(!matches!(p.resolve(link), Link::Broken), "{link}");
            }
            for h in p.headings {
                assert!(
                    matches!(citation(&p.reference(Some(h.id)).unwrap()),Some(Link::Manual(page,Some(s))) if s.id==h.id&&page.id==p.id)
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
        assert!(page.section(heading.id).unwrap().contains("id: revision"));
        let insert = |name: &str| {
            let mut markdown = page.markdown.to_owned();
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
