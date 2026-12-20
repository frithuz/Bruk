use super::{Heading, PAGES, Page};
use std::sync::{Arc, LazyLock};

pub(crate) struct Entry {
    page: usize,
    heading: usize,
    title: Arc<str>,
    label: String,
    body: String,
}

/// One entry per heading, in directory order.
pub(crate) fn entries((index, page): (usize, &Page)) -> impl Iterator<Item = Entry> {
    let title: Arc<str> = page.title.to_lowercase().into();
    page.headings
        .iter()
        .enumerate()
        .map(move |(heading, h)| Entry {
            page: index,
            heading,
            title: title.clone(),
            label: h.text.to_lowercase(),
            body: page.display_markdown(h).to_lowercase(),
        })
}

pub(crate) static INDEX: LazyLock<Vec<Entry>> =
    LazyLock::new(|| PAGES.iter().enumerate().flat_map(entries).collect());

pub(crate) fn indexed<'a>(
    pages: &'a [Page],
    index: &'a [Entry],
) -> impl Iterator<Item = (&'a Page, &'a Entry)> {
    index.iter().map(|entry| (&pages[entry.page], entry))
}

pub struct Hit<'a> {
    pub page: &'a Page,
    pub heading: &'a Heading,
    pub excerpt: String,
}

/// Search the bundled manual. Use [`crate::Catalog::search`] to include module guides.
pub fn search(query: &str, limit: usize) -> Vec<Hit<'static>> {
    rank(indexed(&PAGES, &INDEX), query, limit)
}

/// Rank each passage once, leaving equal scores in directory order.
pub(crate) fn rank<'a>(
    index: impl Iterator<Item = (&'a Page, &'a Entry)>,
    query: &str,
    limit: usize,
) -> Vec<Hit<'a>> {
    let query = query.to_lowercase();
    let terms: Vec<_> = query
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|s| {
            !matches!(
                *s,
                "" | "a" | "i" | "the" | "do" | "how" | "to" | "can" | "is" | "on"
            )
        })
        .collect();
    let mut hits = Vec::new();
    for (page, entry) in index {
        let heading = &page.headings[entry.heading];
        let mut score = 0;
        let mut offset = None;
        for word in &terms {
            let stem = word
                .strip_suffix('y')
                .filter(|s| s.len() >= 4)
                .unwrap_or(word);
            if entry.label.contains(stem) {
                score += 12;
            } else if heading.level == 1 && entry.title.contains(stem) {
                score += 8;
            }
            if let Some(i) = entry.body.find(stem) {
                score += if entry.body.contains(word) { 3 } else { 1 };
                // A declared example is more useful than a link mentioning its ID.
                if entry.body.contains(&format!("\nid: {word}\n")) {
                    score += 6;
                }
                offset.get_or_insert(i);
            }
        }
        if let Some(i) = offset {
            hits.push((std::cmp::Reverse(score), page, heading, entry, i));
        }
    }
    hits.sort_by_key(|r| r.0);
    hits.into_iter()
        .take(limit)
        .map(|(_, page, heading, e, i)| {
            let source = page.display_markdown(heading);
            let start = e.body[..i].chars().count().saturating_sub(64);
            Hit {
                page,
                heading,
                excerpt: source.chars().skip(start).take(200).collect(),
            }
        })
        .collect()
}

#[test]
fn ranked_sections() {
    let ids = |q| {
        search(q, 5)
            .into_iter()
            .map(|h| h.heading.id.as_str())
            .collect::<Vec<_>>()
    };
    let retry = ids("How do I retry a failed check?");
    assert!(
        retry.contains(&"retry-step-on-a-failed-run")
            && retry.contains(&"failure-and-bounded-retries"),
        "{retry:?}"
    );
    assert!(ids("intake settings").contains(&"intake"));
    assert_eq!(ids("retry-check")[0], "failure-and-bounded-retries");
    assert_eq!(ids("onDone"), ids("ondone"));
    assert!(!ids("onDone").is_empty());
    assert!(ids("nonexistentthing").is_empty());
}
