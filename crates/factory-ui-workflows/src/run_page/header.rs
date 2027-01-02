use super::*;
use chrono::{DateTime, Local};
use factory_types::current_unix_seconds;

pub(super) fn toolbar(page: Page) -> impl IntoElement {
    let width = signal(0f32);
    let title = computed(move || {
        page.run.with(|r| {
            (
                r.workflow_name.clone(),
                format!("{} · Run #{}", r.project_name, r.run_number),
            )
        })
    });
    let calls = computed(move || page.description.with(|d| d.calls));
    view()
        .test_id("rp-toolbar")
        .on_layout(move |b: &Bounds<Points>| width.set(b.size.width.0))
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .role(AccessibilityRole::Group)
        .label(move || title.with(|(name, run)| format!("{name}, {run}")))
        .py(px(6.))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(switcher(page))
        .child(work::tabs(page, width))
        .child(
            control()
                .test_id("rp-activity")
                .element_ref(&focus("activity"))
                .accessibility_label(move || {
                    Some(SharedString::from(format!(
                        "Activity, {}",
                        call_count(calls.get())
                    )))
                })
                .on_press(|| nav::open(Screen::Activity(Activity::All)))
                .child(
                    text("Activity")
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text(move || call_count(calls.get()))
                        .tabular_nums()
                        .text_size(px(13.))
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(view().flex_grow(1.))
        .child(
            control()
                .test_id("wf-header-pause")
                .element_ref(&focus("pause"))
                .accessibility_label(|| {
                    Some(SharedString::from(if paused() {
                        "Resume Run"
                    } else {
                        "Pause Run"
                    }))
                })
                .disabled(pause_disabled)
                .on_press(store::toggle_pause_workflow_run)
                .child(
                    text(|| if paused() { "Resume" } else { "Pause" })
                        .text_size(px(13.))
                        .text_color(|| action_color(pause_disabled())),
                ),
        )
        .child(
            control()
                .test_id("wf-header-stop")
                .element_ref(&focus("stop"))
                .accessibility_label("Stop Run")
                .disabled(|| store::active_workflow_run_state().is_terminal())
                .on_press(store::stop_workflow_run)
                .child(
                    text("Stop").text_size(px(13.)).text_color(|| {
                        action_color(store::active_workflow_run_state().is_terminal())
                    }),
                ),
        )
}
fn action_color(disabled: bool) -> palette::Color {
    if disabled {
        palette::text_muted()
    } else {
        palette::text_primary()
    }
}
fn pause_disabled() -> bool {
    !store::active_workflow_run_state().can_pause() && !paused()
}
fn paused() -> bool {
    store::active_workflow_run_state() == RunExecutionState::Paused
}
fn call_count(n: usize) -> String {
    if n == 1 {
        "1 tool call".into()
    } else {
        format!("{n} tool calls")
    }
}
fn control() -> nsh_base::ButtonElement {
    button()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(px(34.))
        .px(px(12.))
        .py(px(5.))
        .gap(px(5.))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::control_bg())
        .rounded(px(8.))
        .hover(|s| s.bg(palette::sidebar_hover_bg()))
        .disabled_style(|s| {
            s.bg(palette::segmented_track_bg())
                .border_color(palette::divider_color())
        })
}
fn switcher(page: Page) -> impl IntoElement {
    let mut tabs = nsh_base::tabs()
        .test_id("rp-switcher")
        .accessibility_label("Run view")
        .orientation(nsh_core::geometry::Axis::Horizontal)
        .flex_row()
        .items_center()
        .flex_wrap()
        .p(px(3.))
        .gap(px(2.))
        .rounded(px(9.))
        .bg(palette::segmented_track_bg());
    for main in Main::ALL {
        let chosen = move || {
            page.screen.with(|screen| match screen {
                Screen::Main(m) => *m == main,
                _ => nav::main_view() == main,
            })
        };
        tabs = tabs.child(
            detail_tab(main.label())
                .test_id(&format!("rp-{}", main.id()))
                .element_ref(&focus(main.id()))
                .selected(chosen)
                .on_press(move || nav::switch(main))
                .px(px(13.))
                .py(px(6.))
                .rounded(px(7.))
                .border_1()
                .border_color(palette::transparent())
                .style_when(chosen, |s| {
                    s.bg(palette::control_bg())
                        .border_color(palette::field_border())
                })
                .hover(|s| s.border_color(palette::field_border()))
                .child(
                    text(main.label())
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || {
                            if chosen() {
                                palette::text_primary()
                            } else {
                                palette::text_secondary()
                            }
                        }),
                ),
        );
    }
    tabs
}

pub(super) fn heading(page: Page) -> impl IntoElement {
    let headline = computed(move || {
        if matches!(page.screen.get(), Screen::Changes(_)) {
            return "What changed".to_owned();
        }
        page.run
            .with(|r| page.description.with(|d| d.headline(r).text))
    });
    let started = computed(move || page.id.with(|id| nav::started_at(id)));
    let task = computed(move || {
        page.run.with(|r| {
            let label = r.work_key.as_ref().map(|key| key.label());
            let title = r
                .facts
                .task
                .as_deref()
                .filter(|s| !s.trim().is_empty() && *s != r.workflow_name);
            match (label, title) {
                (Some(label), Some(title)) => format!("{label}, “{title}”"),
                (Some(label), None) => label,
                (None, Some(title)) => title.to_owned(),
                _ => String::new(),
            }
        })
    });
    let now = signal(current_unix_seconds());
    spawn(async move {
        loop {
            timer(std::time::Duration::from_secs(60)).await;
            now.set(current_unix_seconds());
        }
    });
    let context = computed(move || {
        let mut parts = vec![];
        let task = task.get();
        if !task.is_empty() {
            parts.push(task);
        }
        if let Some(at) = started.get()
            && let Some(stamp) = DateTime::from_timestamp(at, 0)
        {
            let stamp = stamp.with_timezone(&Local);
            let mut start = format!("Started {}", stamp.format("%b %-d at %H:%M"));
            if now.get() >= at {
                start.push_str(&format!(", {}", nav::ago(now.get() - at)));
            }
            parts.push(start);
        }
        parts.join(" · ")
    });
    let expanded = signal(false);
    scroll()
        .test_id("rp-heading-scroll")
        .max_h(relative(0.44))
        .min_w(px(0.))
        .child(
            view()
                .test_id("rp-heading")
                .px(px(24.))
                .pt(px(12.))
                .gap(px(5.))
                .min_w(px(0.))
                .child(
                    text(move || headline.get())
                        .test_id("rp-headline")
                        .role(AccessibilityRole::Header)
                        .shrink_and_wrap()
                        .text_size(px(27.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette::text_primary()),
                )
                .child(when(
                    move || context.with(|s| !s.is_empty()),
                    move || {
                        button()
                            .test_id("rp-context")
                            .element_ref(&focus("context"))
                            .accessibility_label(move || Some(SharedString::from(context.get())))
                            .on_press(move || expanded.update(|v| *v = !*v))
                            .min_w(px(0.))
                            .items_start()
                            .child(
                                text(move || context.get())
                                    .test_id("rp-context-text")
                                    .shrink_and_wrap()
                                    .number_of_lines(move || if expanded.get() { 0u32 } else { 2 })
                                    .text_size(px(13.5))
                                    .text_color(palette::text_secondary()),
                            )
                    },
                ))
                .child(toolbar(page))
                .child(latest::line(page)),
        )
}
