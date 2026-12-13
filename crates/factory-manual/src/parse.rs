use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;

#[derive(Debug)]
pub struct Heading {
    pub text: String,
    pub id: String,
    pub level: u8,
    pub own: Range<usize>,
    pub section: Range<usize>,
}
#[derive(Default)]
pub struct Parsed {
    pub headings: Vec<Heading>,
    pub links: Vec<String>,
    pub fences: Vec<(String, Range<usize>)>,
}

pub fn parse(markdown: &str) -> Parsed {
    let mut out = Parsed::default();
    let mut heading = None;
    for (event, span) in Parser::new_ext(markdown, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                heading = Some(Heading {
                    text: String::new(),
                    id: String::new(),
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
                let slug: String = h
                    .text
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
                    .map(|c| if c == ' ' { '-' } else { c })
                    .collect();
                h.id = slug.clone();
                let mut n = 0;
                while out.headings.iter().any(|prev| prev.id == h.id) {
                    n += 1;
                    h.id = format!("{slug}-{n}");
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
    out
}
