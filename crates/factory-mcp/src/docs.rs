use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "read_docs",
        "Read exact manual Markdown by page and optional section ID. Resume with next_offset in bytes.",
        read,
    );
    help.add(
        "list_docs",
        "Browse direct child pages and the selected page outline. Start at index.",
        list,
    );
    help.add(
        "search_docs",
        "Search installed manual sections. Returns ranked citations and excerpts.",
        search,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    #[schemars(length(min = 1, max = 256))]
    query: String,
    #[schemars(range(min = 1, max = 25))]
    limit: Option<usize>,
}

fn search(a: Search) -> Result<Value, &'static str> {
    let limit = a.limit.unwrap_or(8);
    if a.query.trim().is_empty() || a.query.chars().count() > 256 || !(1..=25).contains(&limit) {
        return Err("Use 1–256 characters and a limit of 1–25.");
    }
    let matches = factory_manual::search(&a.query, limit)
        .into_iter()
        .map(|h| {
            json!({
                "title": h.page.title,
                "page_id": h.page.id,
                "uri": h.page.uri,
                "section_id": h.heading.id,
                "heading": h.heading.text,
                "excerpt": h.excerpt
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"matches": matches}))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Directory {
    page_id: Option<String>,
    offset: Option<usize>,
    #[schemars(range(min = 1, max = 50))]
    limit: Option<usize>,
}

fn list(a: Directory) -> Result<Value, &'static str> {
    let p = factory_manual::page(a.page_id.as_deref().unwrap_or("index"))
        .ok_or("Unknown manual page ID.")?;
    let children = p.children().map(|c| {
        json!({
            "type": "page",
            "page_id": c.id,
            "title": c.title,
            "uri": c.uri,
            "parent": p.id
        })
    });
    let headings = p.headings.iter().map(|h| {
        json!({
            "type": "heading",
            "section_id": h.id,
            "title": h.text,
            "level": h.level,
            "uri": p.uri,
            "page_id": p.id
        })
    });
    let entries = children.chain(headings).collect::<Vec<_>>();
    let offset = a.offset.unwrap_or_default();
    let limit = a.limit.unwrap_or(50);
    if offset > entries.len() || !(1..=50).contains(&limit) {
        return Err("Invalid offset or limit. Use 1–50 entries.");
    }
    let end = (offset + limit).min(entries.len());
    let next = (end < entries.len()).then_some(end);
    Ok(json!({
        "page_id": p.id,
        "title": p.title,
        "uri": p.uri,
        "entries": &entries[offset..end],
        "next_offset": next
    }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Read {
    page_id: String,
    section_id: Option<String>,
    /// UTF-8 byte offset returned by a previous call.
    offset: Option<usize>,
}

fn read(a: Read) -> Result<Value, &'static str> {
    let p = factory_manual::page(&a.page_id).ok_or("Unknown manual page ID.")?;
    let (source, context) = match a.section_id.as_deref() {
        Some(id) => {
            let h = p.heading(id).ok_or("Unknown heading on this page.")?;
            (
                p.section(id).unwrap(),
                p.context(h.own.start)
                    .into_iter()
                    .map(|h| h.text)
                    .collect::<Vec<_>>(),
            )
        }
        None => (p.markdown, vec![p.title]),
    };
    let start = a.offset.unwrap_or_default();
    if !source.is_char_boundary(start) {
        return Err("Use a byte offset returned by read_docs.");
    }
    let end = source.floor_char_boundary((start + 8192).min(source.len()));
    Ok(json!({
        "title": p.title,
        "uri": p.uri,
        "page_id": p.id,
        "section_id": a.section_id,
        "context": context,
        "markdown": &source[start..end],
        "next_offset": (end<source.len()).then_some(end)
    }))
}
