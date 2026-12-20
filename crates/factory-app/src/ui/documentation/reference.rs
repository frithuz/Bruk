use factory_manual::Link;
use factory_ui_common::controls::button;
use nsh_core::{
    element::{ClipboardWrite, set_clipboard_text, set_timeout},
    prelude::*,
};

use super::{Location, palette};

/// Keep a pasted address out of full-text search, including addresses
/// outside the manual. Only the catalog can turn one into a destination.
pub(super) fn is_address(value: &str) -> bool {
    let value = value.trim();
    value.starts_with(['/', '\\'])
        || value.starts_with("../")
        || value.starts_with("./")
        || value.contains("://")
        || value.split_once(':').is_some_and(|(scheme, rest)| {
            !rest.starts_with(' ')
                && !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-.".contains(&b))
        })
}

/// A bundled or module guide reference, as Copy Reference writes it.
pub(super) fn resolve(value: &str) -> Option<Location> {
    match super::guides::catalog().citation(value.trim())? {
        Link::Manual(p, h) => Some(Location {
            page: p.id.clone(),
            section: h.map(|h| h.id.clone()),
        }),
        _ => None,
    }
}

pub(super) fn copy_button(target: Memo<Location>) -> impl IntoElement {
    let copied = signal(false);
    button()
        .test_id("docs-copy")
        .accessibility_label("Copy Reference")
        .on_press(move || {
            let target = target.get_untracked();
            let Some(uri) = super::guides::catalog()
                .page(&target.page)
                .and_then(|p| p.reference(target.section.as_deref()))
            else {
                return;
            };
            let write = set_clipboard_text(uri);
            spawn(async move {
                if write.await == ClipboardWrite::Failed {
                    super::state().update(|s| s.notice = Some("Couldn’t copy the reference."));
                } else {
                    copied.set(true);
                    set_timeout(std::time::Duration::from_millis(1500), move || {
                        copied.set(false)
                    });
                }
            });
        })
        .h(px(28.))
        .w(px(116.))
        .rounded(px(6.))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .focus_visible(|s| s.border_color(palette::link_blue()))
        .child(
            text(move || {
                if copied.get() {
                    "Copied"
                } else {
                    "Copy Reference"
                }
            })
            .text_size(px(12.5)),
        )
}
