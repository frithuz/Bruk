//! The clock belongs to Story and only the displayed words subscribe
//! to a time change. Other pages have no Story timer.
use super::*;
use chrono::{DateTime, Local};
use factory_workflows::run_description::{
    headline::RunLabel,
    story::{Paragraph, Story},
};

mod links;

fn stamp(t: i64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_millis(t).map(|d| d.with_timezone(&Local))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Band {
    Past,
    Current,
    Next,
}
impl Band {
    fn name(self) -> &'static str {
        match self {
            Self::Past => "So far",
            Self::Current => "Right now",
            Self::Next => "What’s next",
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Past => "rp-so-far",
            Self::Current => "rp-right-now",
            Self::Next => "rp-next",
        }
    }
    fn paragraph(self, s: &Story) -> &Paragraph {
        match self {
            Self::Past => &s.past,
            Self::Current => &s.now,
            Self::Next => &s.next,
        }
    }
    fn note(self, s: &Story) -> Option<String> {
        match self {
            Self::Past => {
                let (start, end) = s.past_range?;
                let (start, end) = (stamp(start)?, stamp(end)?);
                let pattern = if start.date_naive() == end.date_naive() {
                    "%H:%M"
                } else {
                    "%b %-d, %H:%M"
                };
                let (a, b) = (
                    start.format(pattern).to_string(),
                    end.format(pattern).to_string(),
                );
                Some(if a == b { a } else { format!("{a} to {b}") })
            }
            Self::Current if s.ended => Some(
                s.ended_ms
                    .and_then(stamp)
                    .map(|at| at.format("%b %-d, %Y at %H:%M").to_string())
                    .unwrap_or_else(|| "End time not recorded".into()),
            ),
            Self::Current => Some(format!("Since {}", stamp(s.since?)?.format("%H:%M"))),
            Self::Next => s.waits_for.clone(),
        }
    }
}
pub(super) fn view_for_run(page: Page) -> impl IntoElement {
    let now = signal(nav::now_ms());
    spawn(async move {
        loop {
            timer(std::time::Duration::from_secs(10)).await;
            now.set(nav::now_ms());
        }
    });
    let id = page.id.get_untracked();
    let expanded = signal(nav::recall(&id, |m| m.folds.contains("story")));
    let story = computed(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                let hold = r
                    .execution_state
                    .is_held()
                    .then(|| page.run.held_summary())
                    .flatten();
                d.story_with_context(
                    r,
                    now.get(),
                    expanded.get(),
                    hold.as_deref(),
                    store::review::draft,
                )
            })
        })
    });
    let reading = links::Reading::track(page, story);
    remembered_scroll(&page.id.get_untracked(), "story")
        .test_id("rp-story-scroll")
        .child(
            view()
                .min_w(px(0.))
                .px(px(10.))
                .pt(px(10.))
                .pb(px(24.))
                .gap(px(7.))
                .child(when(
                    move || story.with(|s| s.expandable),
                    move || {
                        let id = id.clone();
                        let title = move || {
                            if expanded.get() {
                                "Show the short story"
                            } else {
                                "Show the whole story"
                            }
                        };
                        button()
                            .test_id("rp-whole-story")
                            .element_ref(&focus("whole-story"))
                            .self_start()
                            .ml(px(12.))
                            .p(px(4.))
                            .rounded(px(5.))
                            .hover(|s| s.bg(palette::sidebar_hover_bg()))
                            .expanded(move || Some(expanded.get()))
                            .accessibility_label(move || Some(SharedString::from(title())))
                            .on_press(move || {
                                let show = !expanded.get();
                                nav::remember(&id, |m| {
                                    if show {
                                        m.folds.insert("story".into());
                                    } else {
                                        m.folds.remove("story");
                                    }
                                });
                                expanded.set(show);
                            })
                            .child(
                                text(title)
                                    .text_size(px(14.))
                                    .text_color(palette::accent_text()),
                            )
                    },
                ))
                .child(section(page, story, Band::Past, reading.clone()))
                .child(section(page, story, Band::Current, reading.clone()))
                .child(failures(page))
                .child(results(page))
                .child(section(page, story, Band::Next, reading.clone())),
        )
}

fn results(page: Page) -> impl IntoElement {
    let results = computed(move || {
        page.run.with(|r| {
            if r.execution_state == RunExecutionState::Succeeded {
                r.facts.pull_requests.clone()
            } else {
                vec![]
            }
        })
    });
    each(
        move || results.get(),
        |url: &String| url.clone(),
        move |url, _| {
            let url = url.get_untracked();
            factory_workflows::run_facts::pull_request(&url).map(|n| {
                let anchor = focus(format!("pull-request-{url}").as_str());
                inspector::link(format!("Open pull request #{n} · {url}"), move || {
                    nav::open_pull_request(&url)
                })
                .test_id("rp-pull-request")
                .element_ref(&anchor)
                .ml(px(12.))
                .role(AccessibilityRole::Link)
            })
        },
    )
}

fn failures(page: Page) -> impl IntoElement {
    let evidence = computed(move || {
        page.description
            .with(|d| page.run.with(|r| d.failure_evidence(r)))
    });
    let message = computed(move || page.run.with(|r| r.run_diagnostic().map(String::from)));
    dynamic(move || {
        let source = evidence.get();
        let mut row = view()
            .ml(px(12.))
            .gap(px(6.))
            .min_w(px(0.))
            .flex_row()
            .flex_wrap();
        let mut links = false;
        if source.diagnostic.is_none()
            && let Some(error) = message.get()
        {
            let open = signal(false);
            links = true;
            row = row
                .child(
                    inspector::link("Read full diagnostic", move || open.update(|v| *v = !*v))
                        .test_id("rp-diagnostic")
                        .expanded(move || Some(open.get()))
                        .element_ref(&focus("rp-diagnostic")),
                )
                .child(when(
                    move || open.get(),
                    move || {
                        inspector::body(error.clone())
                            .test_id("rp-run-error")
                            .w_full()
                    },
                ));
        }
        for (target, title, id) in [
            (source.call, "Open failed call", "rp-failed-call"),
            (source.diagnostic, "Read full diagnostic", "rp-diagnostic"),
        ] {
            if let Some(key) = target {
                links = true;
                row = row.child(
                    inspector::link(title, move || {
                        nav::open(Screen::Activity(Activity::Entry(key.clone())))
                    })
                    .test_id(id)
                    .element_ref(&focus(id)),
                );
            }
        }
        links.then_some(row)
    })
}

fn section(
    page: Page,
    story: Memo<Story>,
    band: Band,
    reading: links::Reading,
) -> impl IntoElement {
    let paragraph = computed(move || story.with(|s| band.paragraph(s).clone()));
    let note = computed(move || story.with(|s| band.note(s)));
    let current = band == Band::Current;
    let label = computed(move || {
        page.run
            .with(|r| page.description.with(|d| d.headline(r).label))
    });
    when(
        move || paragraph.with(|p| !p.words.is_empty()),
        move || {
            let mut row = view()
                .test_id(band.id())
                .min_w(px(0.))
                .flex_row()
                .flex_wrap()
                .items_start()
                .gap(px(14.))
                .px(px(15.))
                .py(px(16.))
                .rounded(px(12.));
            if current {
                row = row.bg(move || match label.get() {
                    RunLabel::NeedsYou | RunLabel::OnHold => palette::status_warning_bg(),
                    RunLabel::Done => palette::status_success_bg(),
                    RunLabel::Unfinished => palette::status_error_bg(),
                    RunLabel::Stopped => palette::subtle_surface_bg(),
                    RunLabel::Working => palette::status_running_bg(),
                });
            }
            row.child(
                view()
                    .min_w(px(0.))
                    .element_ref(&reading.heading(band))
                    .test_id(&format!("{}-heading", band.id()))
                    .focusable(true)
                    .focus_visible(factory_ui_common::controls::focus_ring)
                    .w(px(120.))
                    .gap(px(4.))
                    .pt(px(4.))
                    .child(
                        text(move || {
                            if current && story.with(|s| s.ended) {
                                "How it ended"
                            } else {
                                band.name()
                            }
                        })
                        .role(AccessibilityRole::Header)
                        .text_size(px(15.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette::text_primary()),
                    )
                    .child(when(
                        move || note.with(Option::is_some),
                        move || {
                            text(move || note.get().unwrap_or_default())
                                .shrink_and_wrap()
                                .text_size(px(13.5))
                                .text_color(palette::text_secondary())
                        },
                    )),
            )
            .child(links::paragraph(page, band, paragraph, reading.clone()))
        },
    )
}
