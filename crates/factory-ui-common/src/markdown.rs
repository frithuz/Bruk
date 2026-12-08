//! Markdown that Bruk shows but didn't write, such as a module's view or an issue's description,
//! which whoever wrote it can't use to do more than show text.

use nsh_base::{text_view, text_view::MarkdownOptions, text_view::TextViewLinks};
use nsh_core::prelude::*;

/// `source` drawn as Markdown from someone Bruk doesn't trust: formulas are off, raw HTML shows
/// as text, and a link opens in the browser only when it is pressed. Its text can be selected.
pub fn untrusted_markdown(source: impl Into<SharedString>) -> impl IntoElement {
    let source = source.into();
    text_view()
        .markdown(move || Some(source.clone()))
        .options(|| MarkdownOptions {
            math: false,
            html: false,
            ..MarkdownOptions::default()
        })
        .selectable(true)
        .links(TextViewLinks::Open)
}
