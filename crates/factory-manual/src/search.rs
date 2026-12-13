use super::{Heading, PAGES, Page};
use std::sync::LazyLock;

struct Entry {
    page: &'static Page,
    heading: &'static Heading,
    title: String,
    label: String,
    body: String,
}
static INDEX: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    PAGES
        .iter()
        .flat_map(|page| {
            page.headings.iter().map(move |h| Entry {
                page,
                heading: h,
                title: page.title.to_lowercase(),
                label: h.text.to_lowercase(),
                body: page.markdown[h.own.clone()].to_lowercase(),
            })
        })
        .collect()
});

pub struct Hit {
    pub page: &'static Page,
    pub heading: &'static Heading,
    pub excerpt: String,
}

/// Rank each passage once, leaving equal scores in directory order.
pub fn search(query: &str, limit: usize) -> Vec<Hit> {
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
    for entry in INDEX.iter() {
        let mut score = 0;
        let mut offset = None;
        for word in &terms {
            let stem = word
                .strip_suffix('y')
                .filter(|s| s.len() >= 4)
                .unwrap_or(word);
            if entry.label.contains(stem) {
                score += 12;
            } else if entry.heading.level == 1 && entry.title.contains(stem) {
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
            hits.push((std::cmp::Reverse(score), entry, i));
        }
    }
    hits.sort_by_key(|r| r.0);
    hits.into_iter()
        .take(limit)
        .map(|(_, e, i)| {
            let source = &e.page.markdown[e.heading.own.clone()];
            let start = e.body[..i].chars().count().saturating_sub(64);
            Hit {
                page: e.page,
                heading: e.heading,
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
            .map(|h| h.heading.id)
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
