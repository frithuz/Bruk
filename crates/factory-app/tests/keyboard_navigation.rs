//! Bounded navigation in a Native Shell command list with a controlled order.
mod common;

use common::*;
use nsh_base::CommandItem;
use nsh_core::prelude::*;
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

#[component]
fn Commands() -> impl IntoElement {
    let selected = signal(SharedString::from("None selected"));
    view()
        .child(
            nsh_base::command()
                .search_accessibility_label("Find")
                .auto_focus(true)
                .items(|| {
                    ["First", "Second", "Inserted", "Target"]
                        .map(|name| CommandItem::new(name, name))
                        .to_vec()
                })
                .on_select(move |id: &SharedString| selected.set(id.clone())),
        )
        .child(text(move || selected.get()))
}

#[test]
fn navigate_from_the_current_highlight_without_activating_it() {
    let mut config = EngineConfig::new(nsh_testing::windowed_root::<Commands>());
    on_a_mac(&mut config);
    let mut app = App::new(Headless::start(config).unwrap());
    let field = "label:Find";
    let target = "role:option[Target]";
    app.wait_for(field).unwrap();
    app.press_key("down").unwrap();
    assert_eq!(app.highlight_to(field, target, 4).unwrap(), 2);
    assert_eq!(app.highlight_to(field, target, 4).unwrap(), 0);
    assert_eq!(
        app.screen().active_descendant(field).unwrap(),
        Some(app.screen().id(target).unwrap())
    );
    let err = app
        .highlight_to(field, "role:option[Absent]", 2)
        .unwrap_err();
    for detail in [field, "Absent", "Second", "2 × down"] {
        assert!(err.contains(detail), "{err}");
    }
    assert!(app.screen().shows("None selected"));
}
