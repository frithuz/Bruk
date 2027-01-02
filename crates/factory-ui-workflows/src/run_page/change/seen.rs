use super::*;
use factory_ui_common::controls::checkbox;
use factory_workflows::run_description::change::{Bookmark, BookmarkStatus};

pub(super) fn summary(ctx: Context, marks: Vec<Bookmark>) -> impl IntoElement {
    let n = marks.len();
    let unit = if n == 1 { "part" } else { "parts" };
    text(move || match ctx.bookmarks.count(&marks) {
        Some(count) => format!("{count} of {n} {unit} seen"),
        None if ctx.bookmarks.failed() => {
            "Couldn’t load Seen marks. Reopen the change to try again.".into()
        }
        None => "Loading Seen marks…".into(),
    })
    .test_id("rp-seen-summary")
    .text_size(px(13.))
    .text_color(palette::text_secondary())
    .shrink_and_wrap()
}

pub(super) fn header(
    ctx: Context,
    key: &str,
    number: usize,
    title: &str,
    mark: Bookmark,
) -> (View, Memo<bool>) {
    let saved = stored(mark);
    let status = computed(move || saved.with(|m| ctx.bookmarks.status(m)));
    let checked = move || status.get() == Some(BookmarkStatus::Seen);
    // A Seen part starts folded. Remember manual disclosure separately
    // for exactly this version so it cannot hide a later change.
    let toggled = ctx.expanded(&format!("fold-{key}"));
    let open = computed(move || toggled.get() == checked());
    let fold = in_view(ctx.key(&format!("section-{key}")).as_str());
    let seen = in_view(ctx.key(&format!("seen-{key}")).as_str());
    fold.on_focus_in(move || reveal(fold));
    seen.on_focus_in(move || reveal(seen));

    let heading = view()
        .p(px(14.))
        .min_w(px(0.))
        .gap(px(5.))
        .child(
            view()
                .flex_row()
                .items_center()
                .min_w(px(0.))
                .gap(px(10.))
                .child(
                    button()
                        .test_id("rp-fold-part")
                        .flex_row()
                        .gap(px(7.))
                        .items_center()
                        .flex_1()
                        .min_w(px(0.))
                        .element_ref(&fold)
                        .expanded(move || Some(open.get()))
                        .accessibility_label(format!("Part {number}. {title}"))
                        .on_press(move || toggled.update(|v| *v = !*v))
                        .child(dynamic(move || {
                            if open.get() {
                                icons::chevron_down(palette::text_muted()).into_element()
                            } else {
                                icons::chevron_right(palette::text_muted()).into_element()
                            }
                        }))
                        .child(
                            text(format!("{number}. {title}"))
                                .test_id("rp-change-title")
                                .role(AccessibilityRole::Header)
                                .text_size(px(17.))
                                .text_color(palette::text_primary())
                                .font_weight(FontWeight::SEMIBOLD)
                                .shrink_and_wrap(),
                        ),
                )
                .child(
                    checkbox(checked, move || {
                        toggled.set(false);
                        ctx.bookmarks.set(saved.get(), !checked());
                    })
                    .element_ref(&seen)
                    .disabled(move || status.get().is_none())
                    .test_id("rp-seen")
                    .accessibility_label(format!("Seen · Part {number}. {title}"))
                    .accessibility_hint("A private bookmark. Checking folds this part.")
                    .flex_row()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .child(inspector::body("Seen")),
                ),
        )
        .child(when(
            move || status.get() == Some(BookmarkStatus::Changed),
            || inspector::label("Changed since you saw it").test_id("rp-seen-changed"),
        ));
    (heading, open)
}
