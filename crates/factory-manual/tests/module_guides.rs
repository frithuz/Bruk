//! BRUK-771: the bundled side of module guides in Bruk's manual.

use factory_manual::{PAGES, Page, page};

fn own_text(p: &Page) -> impl Iterator<Item = (&str, String)> + '_ {
    p.headings
        .iter()
        .map(move |h| (h.id.as_str(), p.display_markdown(h).to_lowercase()))
}

#[test]
fn contents_list_a_modules_group_right_after_building_on_bruk() {
    let index = page("index").unwrap();
    let groups = index
        .headings
        .iter()
        .filter(|h| h.level == 2)
        .map(|h| h.text.as_str())
        .collect::<Vec<_>>();
    let building = groups
        .iter()
        .position(|g| *g == "Building on Bruk")
        .expect("man/README.md lists Building on Bruk");
    assert_eq!(
        groups.get(building + 1),
        Some(&"Modules"),
        "top-level groups in man/README.md: {groups:?}"
    );
}

#[test]
fn bruk_help_discloses_that_installed_guides_are_included_by_default() {
    let help = page("agents/bruk-help").unwrap();
    let disclosure = own_text(help).find(|(_, text)| {
        text.contains("installed")
            && text.contains("guide")
            && text.contains("default")
            && text.contains("model")
    });
    assert!(
        disclosure.is_some(),
        "man/agents/bruk-help.md never says installed module guides are included by default \
         and can reach the client's model"
    );
    let intro = help.display_markdown(&help.headings[0]).to_lowercase();
    assert!(
        !intro.contains("sees only bundled material"),
        "the introduction still says bruk-help sees only bundled material"
    );
}

#[test]
fn the_author_guide_has_single_page_and_multi_page_examples() {
    // Each example is a manifest code block that declares `"manual"` pages.
    let examples = PAGES
        .iter()
        .filter(|p| p.id.starts_with("modules/"))
        .flat_map(|p| p.fences.iter().map(move |(_, r)| &p.markdown[r.clone()]))
        .filter(|code| code.contains("\"manual\""))
        .map(|code| code.matches("\"path\"").count())
        .collect::<Vec<_>>();
    assert!(
        examples.contains(&1) && examples.iter().any(|&pages| pages > 1),
        "page counts of manual examples in the module author guide: {examples:?}"
    );
}
