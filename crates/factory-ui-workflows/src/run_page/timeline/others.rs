use super::*;
use nav::others::{self, Other};

pub(super) fn section(board: Board) -> impl IntoElement {
    let others = board.others;
    let total = computed(move || others.with(|c| c.rows.len() + c.more));
    let scale = computed(move || {
        board.time.with(|t| {
            if t.axis.as_ref().is_some_and(|a| t.through == Some(a.last)) {
                "Bars show time from start to now, including holds.".to_owned()
            } else if let Some(now) = t.through {
                format!("Off scale · As of {}", clock::full(now))
            } else {
                "Times unavailable".to_owned()
            }
        })
    });
    when(
        move || total.get() != 0,
        move || {
            view()
                .min_w(px(0.))
                .mt(px(12.))
                .gap(px(5.))
                .test_id("rp-compared")
                .child(
                    text(move || others.with(|c| format!("Also running in {}", c.name)))
                        .role(AccessibilityRole::Header)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary())
                        .text_size(px(16.))
                        .shrink_and_wrap(),
                )
                .child(dynamic(move || inspector::body(scale.get())))
                .child(each(
                    move || others.with(|c| c.rows.clone()),
                    |r: &Other| r.id.clone(),
                    move |r, _| row(board, r),
                ))
                .child(when(
                    move || total.get() > 5,
                    move || {
                        inspector::link("All active and held runs in Run history", move || {
                            others::all(others.with_untracked(|c| c.project))
                        })
                        .test_id("rp-all-active")
                    },
                ))
        },
    )
}

fn row(board: Board, r: ReadSignal<Other>) -> impl IntoElement {
    let id = r.with_untracked(|r| r.id.clone());
    let anchor = in_view(nav::Focus::OtherRun(id.clone()));
    anchor.on_focus_in(move || reveal(anchor));
    let comparable = computed(move || {
        board.time.with(|t| {
            t.axis.as_ref().is_some_and(|a| {
                t.through == Some(a.last) && r.with(|r| r.started.is_some_and(|at| at <= a.last))
            })
        })
    });
    let stamp = computed(move || {
        let Some(at) = r.with(|r| r.started) else {
            return "Start not recorded".to_owned();
        };
        let mut label = format!("Started {}", clock::full(at));
        if comparable.get() {
            if board
                .time
                .with(|t| t.axis.as_ref().is_some_and(|a| at < a.first))
            {
                label.push_str(" · Before this timeline");
            }
        } else {
            label.push_str(" · Off scale");
        }
        label
    });
    button()
        .min_w(px(0.))
        .w_full()
        .flex_col()
        .gap(px(5.))
        .items_start()
        .test_id("rp-other")
        .element_ref(&anchor)
        .border_t_1()
        .border_color(palette::gridline_color())
        .py(px(8.))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .on_press(move || others::open(&id))
        .accessibility_label(move || {
            Some(SharedString::from(r.with(|r| {
                format!(
                    "{}. {}. {}. {}. Open Timeline",
                    r.name,
                    r.headline,
                    r.attention,
                    stamp.get()
                )
            })))
        })
        .child(
            text(move || r.with(|r| r.name.clone()))
                .shrink_and_wrap()
                .max_w(relative(1.))
                .underline()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::accent_text())
                .text_size(px(14.)),
        )
        .child(
            text(move || r.with(|r| r.headline.clone()))
                .shrink_and_wrap()
                .max_w(relative(1.))
                .text_size(px(14.))
                .text_color(palette::text_primary()),
        )
        .child(
            text(move || r.with(|r| r.attention.clone()))
                .shrink_and_wrap()
                .max_w(relative(1.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || {
                    if r.with(|r| r.needed) {
                        palette::warning_text()
                    } else {
                        palette::text_secondary()
                    }
                })
                .text_size(px(13.)),
        )
        .child(
            text(move || stamp.get())
                .shrink_and_wrap()
                .max_w(relative(1.))
                .text_size(px(13.))
                .text_color(palette::text_secondary()),
        )
        .child(when(move || comparable.get(), move || bar(board, r)))
}

fn bar(board: Board, r: ReadSignal<Other>) -> View {
    let columns = board.columns;
    view()
        .accessibility_elements_hidden(true)
        .h(px(7.))
        .rounded(px(3.))
        .bg(palette::subtle_surface_bg())
        .ml(move || {
            let c = columns.get();
            px(if c.who == c.track { 0. } else { c.who })
        })
        .w(move || px(columns.get().track))
        .child(
            view()
                .test_id("rp-other-bar")
                .absolute()
                .top(px(0.))
                .bottom(px(0.))
                .right(px(0.))
                .left(move || {
                    let w = columns.get().track;
                    let x = board.time.with(|t| {
                        let a = t.axis.as_ref()?;
                        Some(a.position(r.with(|r| r.started)?, w))
                    });
                    px(x.unwrap_or(w))
                })
                .rounded(px(3.))
                .bg(palette::link_blue()),
        )
}
