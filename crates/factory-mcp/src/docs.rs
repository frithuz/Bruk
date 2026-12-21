use std::{path::PathBuf, sync::Arc};

use crate::{guides, server::Help};
use factory_manual::Catalog;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

/// Each call reads installed module guides afresh from `modules`.
pub fn register(help: &mut Help, modules: Option<Arc<PathBuf>>) {
    let load = move || guides::catalog(modules.as_deref().map(PathBuf::as_path));
    let catalog = load.clone();
    help.add(
        "read_docs",
        "Read exact manual Markdown by page and optional section ID. Resume with next_offset in bytes.",
        move |a| read(&catalog(), a),
    );
    let catalog = load.clone();
    help.add(
        "list_docs",
        "Browse direct child pages and the selected page outline. Start at index. Installed module guides are under index.",
        move |a| list(&catalog(), a),
    );
    help.add(
        "search_docs",
        "Search installed manual sections, including installed module guides. Returns ranked citations and excerpts.",
        move |a| search(&load(), a),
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

fn search(catalog: &Catalog, a: Search) -> Result<Value, &'static str> {
    let limit = a.limit.unwrap_or(8);
    if a.query.trim().is_empty() || a.query.chars().count() > 256 || !(1..=25).contains(&limit) {
        return Err("Use 1–256 characters and a limit of 1–25.");
    }
    let matches = catalog
        .search(&a.query, limit)
        .into_iter()
        .map(|h| {
            json!({
                "title": h.page.title,
                "page_id": h.page.id,
                "uri": h.page.uri,
                "section_id": h.heading.id,
                "heading": h.heading.text,
                "excerpt": h.excerpt,
                "module": guides::module(h.page)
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

fn list(catalog: &Catalog, a: Directory) -> Result<Value, &'static str> {
    let p = catalog
        .page(a.page_id.as_deref().unwrap_or("index"))
        .ok_or("Unknown manual page ID.")?;
    let children = catalog.children(p).into_iter().map(|c| {
        json!({
            "type": "page",
            "page_id": c.id,
            "title": c.title,
            "uri": c.uri,
            "parent": p.id,
            "module": guides::module(c)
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
        "module": guides::module(p),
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

fn read(catalog: &Catalog, a: Read) -> Result<Value, &'static str> {
    let p = catalog.page(&a.page_id).ok_or("Unknown manual page ID.")?;
    let (source, context) = match a.section_id.as_deref() {
        Some(id) => {
            let h = p.heading(id).ok_or("Unknown heading on this page.")?;
            (
                p.section(id).unwrap(),
                p.context(h.own.start)
                    .into_iter()
                    .map(|h| h.text.as_str())
                    .collect::<Vec<_>>(),
            )
        }
        None => (p.markdown.as_ref(), vec![p.title.as_str()]),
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
        "module": guides::module(p),
        "section_id": a.section_id,
        "context": context,
        "markdown": &source[start..end],
        "next_offset": (end<source.len()).then_some(end)
    }))
}
