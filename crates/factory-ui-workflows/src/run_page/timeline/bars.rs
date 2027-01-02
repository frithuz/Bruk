use super::*;

pub(super) const MIN: f32 = 104.;
fn line() -> f32 {
    78. * nsh_core::element::font_scaling()
        .multiplier(px(13.5))
        .max(1.)
}
pub(super) fn min_width() -> f32 {
    MIN * nsh_core::element::font_scaling()
        .multiplier(px(13.5))
        .max(1.)
}

#[derive(Clone, PartialEq)]
struct Item {
    bar: Bar,
    at: Placement,
    name: String,
    outcome: String,
    duration: String,
    spoken: String,
    failed: bool,
}
fn item(board: Board, bar: &Bar, at: Placement, actor: &Actor) -> Option<Item> {
    board.visit(bar.visit, |v| {
        let action = match bar.wait {
            Some(WaitingFor::Questions) => "Questions",
            Some(WaitingFor::Permission) => "Permission",
            Some(WaitingFor::Review) => "Review",
            Some(WaitingFor::Setup) => "Setup",
            _ => "",
        };
        let name = if action.is_empty() {
            v.title.clone()
        } else {
            format!("{action} · {}", v.title)
        };
        let start = clock::full(bar.start);
        let elapsed = if bar.live { " so far" } else { "" };
        let precise = clock::precise(bar.duration);
        let sized = if at.minimum {
            ". Minimum display width"
        } else {
            ""
        };
        let failed = v.consequence.adverse
            || matches!(
                v.status,
                factory_workflows::RunStepStatus::Failed
                    | factory_workflows::RunStepStatus::TimedOut
            );
        let result = if failed && v.label() == "Failed" {
            "Didn’t pass"
        } else {
            v.label()
        };
        let outcome = if !action.is_empty() {
            if bar.live { "Waiting" } else { "Wait ended" }
        } else if !bar.live && matches!(result, "Running" | "Waiting") {
            "Worked"
        } else {
            result
        };
        let spoken = format!(
            "{}, {name}, try {}. Started {start}. {precise}{elapsed}. {outcome}{sized}",
            actor.label(),
            v.ordinal
        );
        let duration = format!(
            "{}{}",
            if at.minimum { "* " } else { "" },
            inspector::duration(bar.duration)
        );
        let multiple = board
            .page
            .description
            .with(|d| d.steps[v.step].visits.len() > 1);
        let name = if multiple {
            format!("Try {} · {name}", v.ordinal)
        } else {
            name
        };
        let spoken = if outcome != result {
            format!("{spoken}. Try status · {result}")
        } else {
            spoken
        };
        Item {
            bar: bar.clone(),
            at,
            name,
            outcome: outcome.to_string(),
            duration,
            spoken,
            failed,
        }
    })
}

pub(super) fn plot(board: Board, row: ReadSignal<Row>) -> View {
    let bars = computed(move || {
        let width = board.columns.get().track;
        board.time.with(|t| {
            let Some(axis) = &t.axis else { return vec![] };
            row.with(|r| {
                r.bars
                    .iter()
                    .zip(r.place(axis, width, min_width()))
                    .filter_map(|(b, p)| item(board, b, p, &r.actor))
                    .collect::<Vec<_>>()
            })
        })
    });
    let breaks = computed(move || {
        board.time.with(|t| {
            let w = board.columns.get().track;
            t.axis
                .iter()
                .flat_map(|a| {
                    a.gaps
                        .iter()
                        .map(move |g| (a.position(g.from, w), a.position(g.to, w)))
                })
                .collect::<Vec<_>>()
        })
    });
    view()
        .test_id("rp-plot")
        .role(AccessibilityRole::Cell)
        .w(move || px(board.columns.get().track))
        .min_h(move || {
            px(bars.with(|bars| {
                (bars.iter().map(|b| b.at.line).max().unwrap_or(0) + 1) as f32 * line()
            }))
        })
        .child(
            view()
                .absolute()
                .right(px(0.))
                .top(px(0.))
                .bottom(px(0.))
                .w(px(2.))
                .accessibility_elements_hidden(true)
                .bg(palette::text_primary()),
        )
        .child(dynamic(move || {
            let mut markers = view()
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .right(px(0.))
                .bottom(px(0.))
                .accessibility_elements_hidden(true)
                .pointer_events(nsh_core::PointerEvents::None);
            for (i, (a, b)) in breaks.get().into_iter().enumerate() {
                markers = markers.child(
                    view()
                        .test_id("rp-break")
                        .absolute()
                        .left(px(a))
                        .w(px(b - a))
                        .top(px(0.))
                        .bottom(px(0.))
                        .border_l_1()
                        .border_r_1()
                        .border_color(palette::text_secondary())
                        .bg(palette::subtle_surface_bg())
                        .items_center()
                        .justify_center()
                        .child(
                            text(format!("//\n{}", i + 1))
                                .text_center()
                                .text_size(px(12.))
                                .text_color(palette::text_secondary()),
                        ),
                );
            }
            markers
        }))
        .child(each(
            move || bars.get(),
            |b: &Item| b.bar.key.clone(),
            move |b, _| button_for(board, b),
        ))
}

fn button_for(board: Board, b: ReadSignal<Item>) -> impl IntoElement {
    let Key { visit, interval } = b.with_untracked(|i| i.bar.key.clone());
    let anchor = in_view(format!("time-{visit:?}-{interval}").as_str());
    anchor.on_focus_in(move || reveal(anchor));
    let id = visit.clone();
    let selected = computed(move || board.selected(&id));
    let at = move || b.with(|i| i.at);
    let tone = move || {
        if b.with(|i| i.failed) {
            palette::destructive_text()
        } else {
            palette::link_blue()
        }
    };
    let foreground = move || {
        if selected.get() {
            palette::nav_active_fg()
        } else {
            palette::text_primary()
        }
    };
    button()
        .test_id("rp-time-bar")
        .element_ref(&anchor)
        .accessibility_label(move || Some(SharedString::from(b.with(|i| i.spoken.clone()))))
        .selected(move || selected.get())
        .on_press(move || board.select(&visit))
        .absolute()
        .left(move || px(at().left + 1.))
        .top(move || px(5. + at().line as f32 * line()))
        .w(move || px(at().width - 2.))
        .h(move || px(line() - 10.))
        .rounded(px(8.))
        .border_2()
        .border_color(move || {
            if selected.get() {
                palette::text_primary()
            } else {
                tone()
            }
        })
        .bg(move || {
            if selected.get() {
                palette::nav_active_bg()
            } else {
                palette::status_running_bg()
            }
        })
        .hover(|s| s.border_color(palette::focus_ring()))
        .child(
            view()
                .min_w(px(0.))
                .flex_1()
                .justify_center()
                .px(px(5.))
                .pb(px(3.))
                .accessibility_elements_hidden(true)
                .child(
                    text(move || b.with(|i| i.name.clone()))
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(foreground)
                        .shrink_and_truncate(),
                )
                .child(
                    text(move || b.with(|i| i.duration.clone()))
                        .text_size(px(13.))
                        .text_color(foreground)
                        .shrink_and_truncate(),
                )
                .child(
                    text(move || b.with(|i| i.outcome.clone()))
                        .text_size(px(13.))
                        .text_color(foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .shrink_and_truncate(),
                ),
        )
        .child(
            view()
                .absolute()
                .bottom(px(1.))
                .h(px(3.))
                .rounded_full()
                .accessibility_elements_hidden(true)
                .left(move || px((at().start - at().left).clamp(0., at().width - 10.)))
                .w(move || px((at().end - at().start).clamp(3., at().width - 7.)))
                .opacity(move || if at().minimum { 1_f32 } else { 0_f32 })
                .bg(foreground),
        )
}
