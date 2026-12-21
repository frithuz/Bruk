//! BRUK-771: installed module guides in bruk-help, with no flags. Packages are
//! placed in the profile's `modules/external` folder as Bruk installs them. A
//! guide is declared as `contributions.manual`, an ordered list of pages whose
//! first entry is the landing page.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use factory_manual::PAGES;
use factory_module_api::API_VERSION;
use serde_json::{Value, json};

use super::{
    client::{Client, Sandbox},
    column, rows, text,
};

const OVERVIEW: &str = "# Tracker\n\nConnect Bruk to the glimmerwick tracker. Start with setup.\n";
const SETUP: &str = "# Set up the tracker\n\n## Zanzibarquux token {#token}\n\nPaste the zanzibarquux token.\n\n## Checking the connection\n\nOpen Settings.\n";
const TOKEN: &str = "## Zanzibarquux token {#token}\n\nPaste the zanzibarquux token.\n\n";
const FILTERS: &str = "# Issue filters\n\n## Saved filters\n\nKeep a quorblefinch filter.\n";
const PAPER: &str = "# Paper theme\n\n## Choosing paper\n\nPick the vellumtwine paper.\n";

fn external(env: &Sandbox) -> PathBuf {
    env.root.join("home").join("modules").join("external")
}

/// Write a package whose executable records any launch beside itself.
fn install(env: &Sandbox, id: &str, version: &str, pages: &[(&str, &str, &str)]) -> PathBuf {
    let dir = external(env).join(id);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("bin")).unwrap();
    let run = dir.join("bin/run");
    fs::write(&run, "#!/bin/sh\ntouch \"$0.started\"\n").unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o755)).unwrap();
    let mut declared = Vec::new();
    for (page, path, markdown) in pages {
        // An empty source declares a page without creating its file.
        if !markdown.is_empty() {
            let file = dir.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, markdown).unwrap();
        }
        declared.push(json!({"id": page, "path": path}));
    }
    let package = json!({
        "entrypoint": "bin/run",
        "protocol": {"major": 1, "minor": 0},
        "features": [],
        "required_features": [],
        "manifest": {
            "id": id,
            "name": id,
            "version": version,
            "api_version": API_VERSION,
            "capabilities": [],
            "contributions": {"manual": {"pages": declared}}
        }
    });
    fs::write(dir.join("module.json"), package.to_string()).unwrap();
    dir
}

fn tracker(env: &Sandbox, version: &str, filters: bool) -> PathBuf {
    let mut pages = vec![
        ("overview", "docs/overview.md", OVERVIEW),
        ("setup", "docs/setup.md", SETUP),
    ];
    if filters {
        pages.push(("filters", "docs/filters.md", FILTERS));
    }
    install(env, "acme.tracker", version, &pages)
}

fn paper(env: &Sandbox) -> PathBuf {
    install(
        env,
        "acme.paper",
        "1.0.0",
        &[("setup", "docs/setup.md", PAPER)],
    )
}

fn assert_never_launched(package: &Path) {
    assert!(
        !package.join("bin/run.started").exists(),
        "reading a guide launched {}",
        package.display()
    );
}

/// Module resources by Markdown, after checking every bundled page is unchanged.
fn module_resources(c: &Client<'_>) -> BTreeMap<String, String> {
    let bundled = PAGES
        .iter()
        .map(|p| p.uri.as_str())
        .collect::<BTreeSet<_>>();
    let listed = c.request("resources/list", json!({}));
    let uris = column(&listed["resources"], "uri");
    for page in PAGES.iter() {
        assert!(
            uris.contains(&page.uri.as_str()),
            "missing bundled {}",
            page.uri
        );
    }
    let mut guides = BTreeMap::new();
    for uri in uris.into_iter().filter(|u| !bundled.contains(u)) {
        let read = c.request("resources/read", json!({"uri": uri}));
        let markdown = text(&read["contents"][0]["text"]).to_owned();
        assert!(
            guides.insert(markdown, uri.to_owned()).is_none(),
            "two references serve the same page"
        );
    }
    guides.into_iter().map(|(m, u)| (u, m)).collect()
}

fn uri_of<'a>(guides: &'a BTreeMap<String, String>, markdown: &str) -> &'a str {
    guides
        .iter()
        .find(|(_, m)| *m == markdown)
        .map(|(u, _)| u.as_str())
        .unwrap_or_else(|| {
            panic!(
                "no manual resource serves {:?}; module resources: {:?}",
                markdown.lines().next().unwrap(),
                guides.keys().collect::<Vec<_>>()
            )
        })
}

fn only_match(c: &Client<'_>, query: &str) -> Value {
    let hits = c.call("search_docs", json!({"query": query, "limit": 25}));
    let matches = rows(&hits["matches"]);
    assert_eq!(matches.len(), 1, "{query}: {hits}");
    matches[0].clone()
}

/// Every page reachable from the index through list_docs.
fn reachable(c: &Client<'_>) -> BTreeSet<String> {
    let mut seen = BTreeSet::from(["index".to_owned()]);
    let mut queue = VecDeque::from(["index".to_owned()]);
    while let Some(page) = queue.pop_front() {
        let mut offset = Some(0);
        while let Some(start) = offset {
            let part = c.call(
                "list_docs",
                json!({"page_id": page, "offset": start, "limit": 50}),
            );
            for entry in rows(&part["entries"]) {
                if entry["type"] == "page" {
                    let child = text(&entry["page_id"]).to_owned();
                    if seen.insert(child.clone()) {
                        queue.push_back(child);
                    }
                }
            }
            offset = part["next_offset"].as_u64();
        }
    }
    seen
}

#[test]
#[ignore = "requires a built help executable"]
fn installed_guides_are_listed_searched_and_read_without_launching_modules() {
    let env = Sandbox::new();
    let notes = tracker(&env, "1.0.0", true);
    let theme = paper(&env);
    let c = env.connect(&[]);

    let guides = module_resources(&c);
    assert_eq!(guides.len(), 4, "module resources: {guides:?}");
    for (uri, id) in [
        (uri_of(&guides, OVERVIEW), "acme.tracker"),
        (uri_of(&guides, SETUP), "acme.tracker"),
        (uri_of(&guides, FILTERS), "acme.tracker"),
        (uri_of(&guides, PAPER), "acme.paper"),
    ] {
        assert!(uri.contains(id), "{uri} does not name {id}");
        assert!(
            !uri.starts_with("bruk://manual/modules/"),
            "{uri} shares the bundled modules namespace"
        );
    }

    // Search opens the heading, and its citation reads the same section.
    let token = only_match(&c, "zanzibarquux");
    assert_eq!(token["section_id"], "token", "{token}");
    let page_id = text(&token["page_id"]);
    assert!(
        factory_manual::page(page_id).is_none(),
        "{page_id} collides with a bundled page"
    );
    assert_eq!(text(&token["uri"]), uri_of(&guides, SETUP));
    let section = c.call(
        "read_docs",
        json!({"page_id": page_id, "section_id": "token"}),
    );
    assert_eq!(text(&section["markdown"]), TOKEN);
    assert_eq!(text(&section["uri"]), uri_of(&guides, SETUP));

    // Both modules have a `setup` page and neither replaces the other.
    let theme_setup = only_match(&c, "vellumtwine");
    assert_ne!(theme_setup["page_id"], token["page_id"]);
    assert_eq!(text(&theme_setup["uri"]), uri_of(&guides, PAPER));

    // The landing page lists its child pages in the author's order.
    let landing = only_match(&c, "glimmerwick");
    let children = c.call(
        "list_docs",
        json!({"page_id": landing["page_id"], "limit": 50}),
    );
    let order = rows(&children["entries"])
        .iter()
        .filter(|e| e["type"] == "page")
        .map(|e| text(&e["page_id"]))
        .collect::<Vec<_>>();
    let filters = only_match(&c, "quorblefinch");
    assert_eq!(
        order,
        [page_id, text(&filters["page_id"])],
        "child pages of {landing}"
    );

    // The directory reaches every guide page from the index.
    let pages = reachable(&c);
    for query in ["zanzibarquux", "vellumtwine", "quorblefinch"] {
        let hit = only_match(&c, query);
        assert!(
            pages.contains(text(&hit["page_id"])),
            "list_docs never reaches {hit}"
        );
    }
    drop(c);
    assert_never_launched(&notes);
    assert_never_launched(&theme);
}

#[test]
#[ignore = "requires a built help executable"]
fn a_broken_guide_leaves_the_manual_and_other_guides_working() {
    let env = Sandbox::new();
    tracker(&env, "1.0.0", false);
    let secret = "# Outside the package\n\nThis file is not part of any module.\n";
    fs::create_dir_all(external(&env)).unwrap();
    fs::write(external(&env).join("outside.md"), secret).unwrap();
    install(
        &env,
        "acme.broken",
        "1.0.0",
        &[
            ("escape", "../outside.md", ""),
            ("missing", "docs/missing.md", ""),
            ("setup", "docs/setup.html", "<h1>Not Markdown</h1>"),
        ],
    );
    let c = env.connect(&[]);
    let guides = module_resources(&c);
    assert!(
        !guides.values().any(|m| m == secret),
        "served a file outside the package"
    );
    uri_of(&guides, OVERVIEW);
    uri_of(&guides, SETUP);
    only_match(&c, "zanzibarquux");
}

#[test]
#[ignore = "requires a built help executable"]
fn updates_and_removals_refresh_guides_and_keep_unchanged_references() {
    let env = Sandbox::new();
    tracker(&env, "1.0.0", true);
    let theme = paper(&env);
    let c = env.connect(&[]);
    let before = module_resources(&c);
    let (overview, setup, filters, paper) = (
        uri_of(&before, OVERVIEW).to_owned(),
        uri_of(&before, SETUP).to_owned(),
        uri_of(&before, FILTERS).to_owned(),
        uri_of(&before, PAPER).to_owned(),
    );
    let filters_page = text(&only_match(&c, "quorblefinch")["page_id"]).to_owned();
    drop(c);

    // Version 2 drops the filters page. The paper theme is uninstalled.
    tracker(&env, "2.0.0", false);
    fs::remove_dir_all(theme).unwrap();
    let c = env.connect(&[]);
    let after = module_resources(&c);
    assert_eq!(uri_of(&after, OVERVIEW), overview);
    assert_eq!(uri_of(&after, SETUP), setup);
    assert_eq!(after.len(), 2, "{after:?}");
    for gone in [&filters, &paper] {
        assert!(
            c.response("resources/read", json!({"uri": gone}))
                .get("error")
                .is_some(),
            "{gone} still resolves"
        );
    }
    c.rejects("read_docs", json!({"page_id": filters_page}));
    let hits = c.call("search_docs", json!({"query": "quorblefinch vellumtwine"}));
    assert!(rows(&hits["matches"]).is_empty(), "{hits}");
}
