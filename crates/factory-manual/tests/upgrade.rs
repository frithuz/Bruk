//! The manual has to say how to update Bruk from Terminal (BRUK-916).
use factory_manual::PAGES;

const COMMAND: &str = "/Applications/Bruk.app/Contents/MacOS/Bruk upgrade";

#[test]
fn the_manual_shows_the_upgrade_command_and_says_to_quit_bruk_first() {
    // The innermost section that shows the command on a line of its own, to copy.
    let section = PAGES
        .iter()
        .flat_map(|page| {
            page.headings
                .iter()
                .map(|heading| &page.markdown[heading.section.clone()])
        })
        .filter(|section| section.lines().any(|line| line.trim() == COMMAND))
        .min_by_key(|section| section.len())
        .unwrap_or_else(|| panic!("no page of the manual shows `{COMMAND}`"));

    let words = section
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        words.contains("quit bruk"),
        "the section with the command doesn't say to quit Bruk first:\n{section}"
    );
}
