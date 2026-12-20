use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;

#[derive(Debug)]
pub struct Heading<T = String> {
    pub text: T,
    pub id: T,
    pub attribute: Option<Range<usize>>,
    pub level: u8,
    pub own: Range<usize>,
    pub section: Range<usize>,
}
#[derive(Debug, Default)]
pub struct Parsed {
    pub headings: Vec<Heading>,
    pub links: Vec<String>,
    pub fences: Vec<(String, Range<usize>)>,
}

pub fn parse(markdown: &str) -> Result<Parsed, String> {
    let mut out = Parsed::default();
    let mut heading = None;
    let options = Options::ENABLE_TABLES | Options::ENABLE_HEADING_ATTRIBUTES;
    for (event, span) in Parser::new_ext(markdown, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, id, .. }) => {
                let attribute = id.as_ref().map(|_| {
                    let source = &markdown[span.clone()];
                    let start = source.rfind('{').unwrap();
                    let end = source.rfind('}').unwrap() + 1;
                    span.start + source[..start].trim_end().len()..span.start + end
                });
                heading = Some(Heading {
                    text: String::new(),
                    id: id.map(|s| s.into_string()).unwrap_or_default(),
                    attribute,
                    level: level as u8,
                    own: span.start..markdown.len(),
                    section: span.start..markdown.len(),
                })
            }
            Event::Text(s) | Event::Code(s) => {
                if let Some(h) = &mut heading {
                    h.text.push_str(&s)
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                let mut h = heading.take().unwrap();
                if h.attribute.is_none() {
                    h.id = h
                        .text
                        .to_lowercase()
                        .chars()
                        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                        .map(|c| if c == ' ' { '-' } else { c })
                        .collect();
                }
                if h.id.is_empty()
                    || !h
                        .id
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return Err(format!(
                        "invalid heading ID {:?} for {:?}. Use {{#distinct-id}} with letters, numbers, hyphens or underscores.",
                        h.id, h.text
                    ));
                }
                if let Some(prev) = out.headings.iter().find(|prev| prev.id == h.id) {
                    let line =
                        |heading: &Heading| markdown[..heading.own.start].lines().count() + 1;
                    return Err(format!(
                        "duplicate heading ID #{} for {:?} (line {}) and {:?} (line {}). \
                         Give the new heading a distinct ID with {{#distinct-id}} and keep the published ID on the original.",
                        h.id,
                        prev.text,
                        line(prev),
                        h.text,
                        line(&h)
                    ));
                }
                if let Some(prev) = out.headings.last_mut() {
                    prev.own.end = h.own.start;
                }
                for prev in out
                    .headings
                    .iter_mut()
                    .rev()
                    .take_while(|p| p.level >= h.level)
                {
                    prev.section.end = prev.section.end.min(h.section.start);
                }
                out.headings.push(h);
            }
            Event::Start(Tag::Link { dest_url, .. }) => out.links.push(dest_url.to_string()),
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                let source = &markdown[span.clone()];
                if let (Some(first), Some(last)) = (source.find('\n'), source.rfind('\n'))
                    && first < last
                    && source[last + 1..].trim_start().starts_with(['`', '~'])
                {
                    out.fences.push((
                        info.to_string(),
                        span.start + first + 1..span.start + last + 1,
                    ));
                }
            }
            _ => (),
        }
    }
    Ok(out)
}
