//! Bruk's bundled manual. All ranges refer to original Markdown bytes.
mod links;
#[cfg(test)]
mod parse;
use std::ops::Range;

#[derive(Debug)]
pub struct Heading {
    pub text: &'static str,
    pub id: &'static str,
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
        let index = page("index").unwrap();
        assert_eq!(index.children().next().unwrap().id, "projects");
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
        let s = "# Å\n\n## A\n```yaml\n# ignored\n```\n### A\n🙂\n## B\n";
        let p = parse::parse(s);
        assert_eq!(&s[p.fences[0].1.clone()], "# ignored\n");
        assert_eq!(p.headings.len(), 4);
        assert_eq!(p.headings[2].id, "a-1");
        assert_eq!(&s[p.headings[2].section.clone()], "### A\n🙂\n");
        assert_eq!(p.headings[1].section.end, p.headings[3].own.start);
        assert_eq!(p.headings[1].own.end, p.headings[2].own.start);
    }
}
mod search;
pub use search::{Hit, search};
