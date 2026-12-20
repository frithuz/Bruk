use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use super::{
    client::{Client, Sandbox, version},
    column, repo, rows, text,
};
use factory_manual::PAGES;
use serde_json::{Value, json};

fn sources(root: &Path, dir: &Path, pages: &mut BTreeMap<String, Vec<u8>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let path = entry.path();
        if kind.is_dir() {
            sources(root, &path, pages);
        } else if kind.is_file()
            && path.extension().is_some_and(|s| s == "md")
            && entry.file_name() != "AGENTS.md"
        {
            let key = if entry.file_name() == "README.md" {
                dir.to_path_buf()
            } else {
                path.with_extension("")
            };
            let id = key.strip_prefix(root).unwrap().to_str().unwrap();
            let uri = format!("bruk://manual/{}", if id.is_empty() { "index" } else { id });
            assert!(pages.insert(uri, fs::read(path).unwrap()).is_none());
        }
    }
}

fn resource(c: &Client<'_>, uri: &str) -> String {
    let result = c.request("resources/read", json!({"uri":uri}));
    let page = &result["contents"][0];
    assert_eq!(page["mimeType"], "text/markdown", "{uri}");
    text(&page["text"]).to_owned()
}

#[test]
#[ignore = "requires a built help executable"]
fn resources() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let root = repo().join("man");
    let mut pages = BTreeMap::new();
    sources(&root, &root, &mut pages);
    let resources = c.request("resources/list", json!({}));
    assert_eq!(rows(&resources["resources"]).len(), pages.len());
    for page in rows(&resources["resources"]) {
        let uri = text(&page["uri"]);
        assert_eq!(page["description"], format!("Bruk {}", version()));
        let bytes = pages
            .remove(uri)
            .unwrap_or_else(|| panic!("unexpected resource {uri}"));
        assert!(
            resource(&c, uri).as_bytes() == bytes,
            "{uri} differs from Markdown"
        );
    }
    assert!(pages.is_empty());
    for uri in [
        "file:///tmp/x",
        "bruk://manual/../docs",
        "bruk://manual/missing",
        "bruk://manual/AGENTS",
        "bruk://manual/docs/architecture",
    ] {
        assert!(
            c.response("resources/read", json!({"uri":uri}))
                .get("error")
                .is_some(),
            "{uri}"
        );
    }
}

fn next_offset(result: &Value, offset: u64) -> Option<u64> {
    let next = result.get("next_offset").unwrap();
    if next.is_null() {
        return None;
    }
    let next = next.as_u64().unwrap();
    assert!(next > offset, "pagination stalled at {offset}");
    Some(next)
}

fn directory(c: &Client<'_>, key: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut next = Some(0);
    while let Some(offset) = next {
        let page = c.call(
            "list_docs",
            json!({"page_id":key,"limit":5,"offset":offset}),
        );
        for item in rows(&page["entries"]) {
            let kind = text(&item["type"]);
            let id = match kind {
                "page" => {
                    assert_eq!(item["parent"], key);
                    text(&item["page_id"])
                }
                "heading" => text(&item["section_id"]),
                _ => panic!("unexpected entry {item}"),
            };
            entries.push((kind.into(), id.into()));
        }
        next = next_offset(&page, offset);
    }
    entries
}

fn read(c: &Client<'_>, key: &str, section: Option<&str>) -> String {
    let mut markdown = String::new();
    let mut next = Some(0);
    while let Some(offset) = next {
        let part = c.call(
            "read_docs",
            json!({"page_id":key,"section_id":section,"offset":offset}),
        );
        if let Some(id) = section {
            let reference = format!("{}#{}", text(&part["uri"]), text(&part["section_id"]));
            assert_eq!(
                reference,
                factory_manual::page(key)
                    .unwrap()
                    .reference(Some(id))
                    .unwrap()
            );
        }
        markdown.push_str(text(&part["markdown"]));
        next = next_offset(&part, offset);
    }
    markdown
}

#[test]
#[ignore = "requires a built help executable"]
fn installed_manual() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    for query in [
        "intake settings",
        "How do I retry a failed check?",
        "onDone",
        "ONDONE",
        "zzzzznotfound",
    ] {
        let hits = c.call("search_docs", json!({"query":query,"limit":8}));
        let actual = rows(&hits["matches"])
            .iter()
            .map(|h| json!([h["page_id"], h["section_id"], h["excerpt"]]))
            .collect::<Vec<_>>();
        let expected = factory_manual::search(query, 8)
            .iter()
            .map(|h| json!([h.page.id, h.heading.id, h.excerpt]))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{query}");
    }
    let resources = c.request("resources/list", json!({}));
    assert_eq!(
        column(&resources["resources"], "uri"),
        PAGES.iter().map(|p| p.uri.as_str()).collect::<Vec<_>>()
    );
    for page in PAGES.iter() {
        assert_eq!(resource(&c, &page.uri), page.markdown, "{}", page.id);
        let expected = page
            .children()
            .map(|child| ("page".into(), child.id.clone()))
            .chain(
                page.headings
                    .iter()
                    .map(|h| ("heading".into(), h.id.clone())),
            )
            .collect::<Vec<_>>();
        assert_eq!(directory(&c, &page.id), expected, "{}", page.id);
        for heading in &page.headings {
            let part = read(&c, &page.id, Some(&heading.id));
            assert_eq!(
                part,
                page.markdown[heading.section.clone()],
                "{}#{}",
                page.uri,
                heading.id
            );
        }
    }
}

#[test]
#[ignore = "requires a built help executable"]
fn search() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let find = |q: &str| c.call("search_docs", json!({"query":q,"limit":5}))["matches"].take();
    assert!(
        rows(&find("Intake settings"))
            .iter()
            .any(|m| m["page_id"] == "projects/issues" && m["section_id"] == "intake")
    );
    assert!(read(&c, "projects/issues", Some("intake")).contains("## Intake"));
    assert_eq!(find("zzzzznotfound"), json!([]));
    assert_eq!(
        find("retry-check")[0]["section_id"],
        "failure-and-bounded-retries"
    );
    assert_eq!(find("onDone"), find("ONDONE"));
    let hits = find("How do I retry a failed check?");
    for id in ["retry-step-on-a-failed-run", "failure-and-bounded-retries"] {
        assert!(column(&hits, "section_id").contains(&id), "{hits}");
    }
    c.rejects("search_docs", json!({"query":""}));
    c.rejects("search_docs", json!({"query":"abc","limit":26}));
}

#[test]
#[ignore = "requires a built help executable"]
fn list_docs() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let mut seen = BTreeSet::new();
    let mut visit = vec!["index".to_owned()];
    while let Some(key) = visit.pop() {
        assert!(seen.insert(key.clone()), "repeat page {key}");
        for (kind, id) in directory(&c, &key) {
            if kind == "page" {
                visit.push(id);
            }
        }
    }
    assert!(seen.contains("modules/agent-providers"));
    let resources = c.request("resources/list", json!({}));
    assert_eq!(
        seen,
        column(&resources["resources"], "name")
            .into_iter()
            .map(str::to_owned)
            .collect()
    );
    c.rejects("list_docs", json!({"page_id":"missing"}));
}

#[test]
#[ignore = "requires a built help executable"]
fn read_docs() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let key = "workflows/statecharts";
    let source = resource(&c, "bruk://manual/workflows/statecharts");
    assert_eq!(source, read(&c, key, None));
    for (section, example) in [
        ("approval-and-waiting-cycles", "revision"),
        ("failure-and-bounded-retries", "retry-check"),
    ] {
        let passage = read(&c, key, Some(section));
        assert!(
            passage.contains(&format!("id: {example}")) && source.contains(&passage),
            "{section}"
        );
    }
    let parent = read(&c, "workflows", Some("parallel-blocks"));
    let child = read(&c, "workflows", Some("when-lanes-conflict"));
    assert_eq!(parent.matches(&child).count(), 1);
    c.rejects("read_docs", json!({"page_id":key,"section_id":"intake"}));
    c.rejects("read_docs", json!({"page_id":"../docs"}));
}

// These four cases require the corresponding edits in the incremental rebuild check.
fn before(items: &[(String, String)], first: (&str, &str), second: (&str, &str)) {
    let position = |key: (&str, &str)| {
        items
            .iter()
            .position(|(kind, id)| kind == key.0 && id == key.1)
            .unwrap_or_else(|| panic!("missing {key:?} in {items:?}"))
    };
    assert!(position(first) < position(second), "{items:?}");
}

#[test]
#[ignore = "requires edited Markdown"]
fn fixture_editorial_order() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    before(
        &directory(&c, "index"),
        ("page", "agents"),
        ("page", "projects"),
    );
    before(
        &directory(&c, "workflows/statecharts"),
        ("heading", "outline-fixture"),
        ("heading", "approval-and-waiting-cycles"),
    );
}

#[test]
#[ignore = "requires edited Markdown"]
fn fixture_earlier_page() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let hits = c.call(
        "search_docs",
        json!({"query":"How do I retry a failed check?","limit":8}),
    );
    let matches = rows(&hits["matches"])
        .iter()
        .map(|m| (text(&m["page_id"]).into(), text(&m["section_id"]).into()))
        .collect::<Vec<_>>();
    let heading = "retry-step-on-a-failed-run";
    before(&matches, ("projects", heading), ("workflows", heading));
}

#[test]
#[ignore = "requires edited Markdown"]
fn fixture_repeated_headings() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    for (id, marker) in [("repeat", "First."), ("other-repeat", "Second.")] {
        let passage = c.call(
            "read_docs",
            json!({"page_id":"about/fixture","section_id":id}),
        );
        assert_eq!(rows(&passage["context"]).last().unwrap(), "Repeat");
        assert_eq!(
            text(&passage["markdown"])
                .split_once('\n')
                .unwrap()
                .1
                .trim(),
            marker,
            "{id}"
        );
    }
}

#[test]
#[ignore = "requires edited Markdown"]
fn fixture_earlier_example() {
    let env = Sandbox::new();
    let c = env.connect(&[]);
    let examples = c.call("list_examples", json!({"topic":"retry-check"}));
    let ids = column(&examples["examples"], "id");
    let position = |id: &str| ids.iter().position(|s| *s == id).unwrap();
    assert!(
        position("manual/workflows/statecharts/greeting")
            < position("manual/workflows/statecharts/retry-check"),
        "{ids:?}"
    );
    assert_eq!(
        c.call("validate_workflow", json!({"yaml":c.chart("greeting")}))["valid"],
        true
    );
}
