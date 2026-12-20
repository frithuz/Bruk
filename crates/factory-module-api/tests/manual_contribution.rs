//! BRUK-771: a module manifest can declare bundled Markdown help for Bruk's manual.
//!
//! The tests describe the contribution as `contributions.manual`, an ordered list of pages.
//! The first page is the guide's landing page and the rest follow in the author's order.

use factory_module_api::{API_VERSION, ModuleManifest};
use serde_json::{Value, json};

fn manifest(manual: Value) -> Value {
    json!({
        "id": "acme.tracker",
        "name": "Tracker",
        "version": "1.0.0",
        "api_version": API_VERSION,
        "contributions": {"manual": manual}
    })
}

fn parse(value: Value) -> ModuleManifest {
    serde_json::from_value(value).expect("a manifest with a manual contribution parses")
}

#[test]
fn a_manifest_keeps_its_single_page_and_multi_page_guides() {
    for manual in [
        json!({"pages": [{"id": "theme", "path": "docs/theme.md"}]}),
        json!({"pages": [
            {"id": "overview", "path": "docs/overview.md"},
            {"id": "setup", "path": "docs/setup.md"},
            {"id": "filters", "path": "docs/filters/README.md"}
        ]}),
    ] {
        let parsed = parse(manifest(manual.clone()));
        assert!(
            !parsed.contributions.is_empty(),
            "a guide is a contribution: {manual}"
        );
        parsed
            .validate()
            .unwrap_or_else(|e| panic!("valid guide rejected: {e}: {manual}"));
        let written = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            written["contributions"]["manual"], manual,
            "the manifest dropped or changed the declared pages"
        );
    }
}

#[test]
fn validation_reports_unsafe_paths_and_repeated_page_ids() {
    for (manual, culprit) in [
        (
            json!({"pages": [{"id": "setup", "path": "../outside.md"}]}),
            "../outside.md",
        ),
        (
            json!({"pages": [{"id": "setup", "path": "docs/../../outside.md"}]}),
            "docs/../../outside.md",
        ),
        (
            json!({"pages": [{"id": "setup", "path": "/etc/setup.md"}]}),
            "/etc/setup.md",
        ),
        (
            json!({"pages": [{"id": "setup", "path": "https://example.com/setup.md"}]}),
            "https://example.com/setup.md",
        ),
        (
            json!({"pages": [{"id": "setup", "path": "docs/setup.html"}]}),
            "docs/setup.html",
        ),
        (
            json!({"pages": [
                {"id": "setup", "path": "docs/setup.md"},
                {"id": "setup", "path": "docs/other.md"}
            ]}),
            "setup",
        ),
        (
            json!({"pages": [{"id": "../index", "path": "docs/setup.md"}]}),
            "../index",
        ),
    ] {
        let parsed = parse(manifest(manual.clone()));
        let error = parsed
            .validate()
            .expect_err(&format!("accepted an invalid guide: {manual}"))
            .to_string();
        assert!(error.contains(culprit), "{error} does not name {culprit}");
    }
}

#[test]
fn the_protocol_schema_declares_the_manual_contribution() {
    let schema: Value =
        serde_json::from_str(include_str!("../../../protocol/1.0/manifest.schema.json")).unwrap();
    let manual = &schema["$defs"]["contributions"]["properties"]["manual"];
    assert!(
        manual.is_object(),
        "manifest.schema.json has no contributions.manual"
    );
}
