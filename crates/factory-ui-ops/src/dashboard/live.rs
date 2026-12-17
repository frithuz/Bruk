//! A run with several decisions has one heading and one link per decision.

use super::{ReturnTo, Section, card, dashboard_link};
use factory_store::{DashboardStatus as Status, DashboardWork, dashboard_work};
use factory_ui_common::controls::button;
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use nsh_core::prelude::*;

fn label(status: Status) -> &'static str {
    match status {
        Status::Attention => "Needs attention",
        Status::Running => "Running",
        Status::Review => "Ready for review",
        Status::Failed => "Failed",
    }
}

fn color(status: Status) -> palette::Color {
    match status {
        Status::Attention => palette::warning_text(),
        Status::Running => palette::link_blue(),
        Status::Review => palette::success_text(),
        Status::Failed => palette::destructive_text(),
    }
}

// Keep usage within reach when many projects have outstanding work.
const PREVIEW: usize = 6;

pub(super) fn current_work() -> impl IntoElement {
    let work = computed(dashboard_work);
    let expanded = signal(false);
    // A request may be answered while away. Fall back to the first action
    // left, and expand the list if the returning row is beyond the preview.
    let back = global::<ReturnTo>();
    if let Some((Section::Current, target)) = back.get_untracked().0 {
        work.with_untracked(|items| {
            match items
                .iter()
                .position(|item| item.actions.iter().any(|a| a.target == target))
            {
                Some(index) => expanded.set(index >= PREVIEW),
                None => back.set(ReturnTo(
                    items
                        .first()
                        .map(|item| (Section::Current, item.actions[0].target.clone())),
                )),
            }
        });
    }

    let pair = move |first, second| {
        view()
            .basis(px(310.0))
            .flex_grow(1.0)
            .flex_shrink(1.0)
            .flex_row()
            .gap(px(10.0))
            .child(count(first, work))
            .child(count(second, work))
    };
    card()
        .test_id("dashboard-live")
        .p(px(16.0))
        .gap(px(12.0))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(12.0))
                .gap_y(px(4.0))
                .child(
                    text("Current work")
                        .role(AccessibilityRole::Header)
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Each run or chat counts once, even with several requests.")
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
        )
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(pair(Status::Attention, Status::Running))
                .child(pair(Status::Review, Status::Failed)),
        )
        .child(when(
            move || work.with(Vec::is_empty),
            || {
                text("No current work for this selection.")
                    .text_size(px(13.0))
                    .text_color(palette::text_muted())
            },
        ))
        .child(view().child(each(
            move || {
                work.with(|items| {
                    if expanded.get() {
                        items.clone()
                    } else {
                        items.iter().take(PREVIEW).cloned().collect()
                    }
                })
            },
            |item| item.actions[0].target.clone(),
            |item, _| dynamic(move || item.with(work_row)),
        )))
        .child(when(
            move || work.with(Vec::len) > PREVIEW,
            move || {
                button()
                    .test_id("dashboard-live-expand")
                    .on_press(move || expanded.update(|open| *open = !*open))
                    .expanded(move || Some(expanded.get()))
                    .rounded(px(6.0))
                    .py(px(5.0))
                    .hover(|s| s.bg(palette::sidebar_hover_bg()))
                    .child(
                        text(move || {
                            if expanded.get() {
                                "Show fewer".to_owned()
                            } else {
                                format!("Show all {} items", work.with(Vec::len))
                            }
                        })
                        .text_size(px(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::accent_text()),
                    )
            },
        ))
}

fn count(status: Status, work: Memo<Vec<DashboardWork>>) -> impl IntoElement {
    let number =
        computed(move || work.with(|items| items.iter().filter(|i| i.status == status).count()));
    view()
        .accessible(true)
        .label(move || format!("{}, {}", label(status), number.get()))
        .flex_1()
        .min_w(px(0.0))
        .rounded(px(8.0))
        .bg(palette::subtle_surface_bg())
        .gap(px(3.0))
        .px(px(12.0))
        .py(px(9.0))
        .child(
            text(label(status))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(
            text(move || number.get().to_string())
                .text_size(px(22.0))
                .tabular_nums()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(status)),
        )
}

fn work_row(item: &DashboardWork) -> AnyElement {
    let mut row = view()
        .border_t_1()
        .border_color(palette::divider_color())
        .py(px(3.0));
    for (index, action) in item.actions.iter().enumerate() {
        let mut content = view().flex_1().min_w(px(0.0)).gap(px(3.0));
        if index == 0 {
            content = content.child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        text(label(item.status))
                            .flex_shrink_0()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color(item.status)),
                    )
                    .child(
                        text(item.project.clone())
                            .shrink_and_truncate()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        text(item.title.clone())
                            .shrink_and_truncate_middle()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_primary()),
                    ),
            );
        }
        row = row.child(
            dashboard_link(Section::Current, action.target.clone())
                .accessibility_label(format!(
                    "Open {} · {} · {} · {}",
                    item.project,
                    item.title,
                    label(item.status),
                    action.reason
                ))
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .px(px(6.0))
                .py(px(6.0))
                .child(
                    content.child(
                        text(action.reason.clone())
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(palette::text_secondary()),
                    ),
                )
                .child(icons::chevron_right(palette::text_muted())),
        );
    }
    row.into_element()
}
