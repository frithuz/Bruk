//! Foldable file previews shared by chats, held settings changes and workflow runs.

use std::collections::BTreeSet;

use factory_types::{DiffFileChange, DiffLineKind};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_base::{DiffIndicators, DiffLayout, collapsible, diff_view};
use nsh_core::prelude::*;

use crate::controls::button;

mod patch;
pub use patch::{PatchControls, closed_by_default, patch_card};

/// `scope` distinguishes the same path in different worktrees or lanes.
/// The disclosure stays mounted when this or another file is folded.
pub fn diff_file_card(
    file: &DiffFileChange,
    is_untracked: bool,
    collapsed_files: Signal<BTreeSet<String>>,
    scope: &str,
) -> impl IntoElement + use<> {
    let key = format!("{scope}{}", file.path);
    let toggle = key.clone();
    let open = computed(move || collapsed_files.with(|set| !set.contains(&key)));
    let hint = format!(
        "{}{} additions, {} deletions",
        if is_untracked { "New file, " } else { "" },
        file.additions,
        file.deletions,
    );
    let header = button()
        .test_id(&format!("diff-trigger-{}", file.path))
        .accessibility_label(format!("Toggle diff for {}", file.path))
        .accessibility_hint(hint)
        .expanded(move || Some(open.get()))
        .on_press(move || {
            collapsed_files.update(|set| {
                if !set.remove(&toggle) {
                    set.insert(toggle.clone());
                }
            });
        })
        .w_full()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(10.0))
        .py(px(7.5))
        .rounded(px(8.0))
        .focus_visible(|s| crate::controls::focus_ring(s).outline_offset(px(-2.0)))
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(dynamic(move || {
            if open.get() {
                icons::chevron_down(palette::text_muted()).into_element()
            } else {
                icons::chevron_right(palette::text_muted()).into_element()
            }
        }))
        .child(
            text(file.path.clone())
                .flex_1()
                .shrink_and_wrap()
                .app_class("font-mono")
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(is_untracked.then(|| {
            text("New")
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(palette::status_success_bg())
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::success_text())
        }))
        .child(
            text(format!("+{}", file.additions))
                .flex_shrink_0()
                .app_class("font-mono")
                .tabular_nums()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::diff_add_text()),
        )
        .child(
            text(format!("−{}", file.deletions))
                .flex_shrink_0()
                .app_class("font-mono")
                .tabular_nums()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::diff_del_text()),
        );
    collapsible()
        .test_id("diff-file-card")
        .rounded(px(8.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .open(move || open.get())
        .child(header)
        .content(preview(file))
}

/// The saved preview contains the first hunk header and a bounded list of
/// lines, sometimes from several hunks. Keep the header intact, reconstruct
/// both sides from those lines, and avoid inventing source line numbers.
pub fn preview(file: &DiffFileChange) -> View {
    let mut body = view()
        .test_id("diff-preview")
        .border_t_1()
        .border_color(palette::divider_color())
        .py(px(5.0));
    if !file.hunk_header.is_empty() || file.lines.is_empty() {
        let description = if file.hunk_header.is_empty() {
            "No preview available".to_owned()
        } else {
            file.hunk_header.clone()
        };
        body = body.child(
            text(description)
                .selectable(true)
                .px(px(10.0))
                .py(px(2.5))
                .app_class("font-mono")
                .text_size(px(11.0))
                .text_color(palette::text_subdued()),
        );
    }
    if file.lines.is_empty() {
        return body;
    }
    let mut old = String::new();
    let mut new = String::new();
    let mut additions = 0;
    let mut deletions = 0;
    for line in &file.lines {
        if line.kind != DiffLineKind::Added {
            old.push_str(&line.text);
            old.push('\n');
        } else {
            additions += 1;
        }
        if line.kind != DiffLineKind::Removed {
            new.push_str(&line.text);
            new.push('\n');
        } else {
            deletions += 1;
        }
    }
    if file.additions > additions || file.deletions > deletions {
        body = body.child(
            text(format!("Preview · {} lines", file.lines.len()))
                .test_id("diff-truncated")
                .px(px(10.0))
                .text_size(px(11.0))
                .text_color(palette::text_muted()),
        );
    }
    // Virtualize tall previews, keep the context the agent supplied and
    // scroll long lines horizontally. Classic marks edits with + and −.
    const ROW: f32 = 19.0;
    body.child(
        diff_view()
            .test_id("diff-lines")
            .layout(DiffLayout::Unified)
            .old_value(old)
            .new_value(new)
            .language(file.path.clone())
            .indicators(DiffIndicators::Classic)
            .expand_all(true)
            .line_numbers(false)
            .font_size(px(11.5))
            .line_height(px(ROW))
            .min_w(px(0.0))
            .h(px(file.lines.len().min(18) as f32 * ROW)),
    )
}
