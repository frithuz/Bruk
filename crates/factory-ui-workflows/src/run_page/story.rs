//! The clock belongs to Story and only the displayed words subscribe
//! to a time change. Other pages have no Story timer.
use super::*;
use chrono::{DateTime, Local};
use factory_types::current_unix_millis;
use factory_workflows::run_description::story::{Paragraph, Story};

fn stamp(t: i64) -> Option<DateTime<Local>> {
    DateTime::from_timestamp_millis(t).map(|d| d.with_timezone(&Local))
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
            Self::Current => Some(format!("Since {}", stamp(s.since?)?.format("%H:%M"))),
            Self::Next => s.waits_for.clone(),
        }
    }
}
pub(super) fn view_for_run(page: Page) -> impl IntoElement {
    let now = signal(current_unix_millis());
    spawn(async move {
        loop {
            timer(std::time::Duration::from_secs(10)).await;
            now.set(current_unix_millis());
        }
    });
    let story = computed(move || {
        page.description
            .with(|d| page.run.with(|r| d.story(r, now.get())))
    });
    remembered_scroll(&page.id.get_untracked(), "story")
        .test_id("rp-story-scroll")
        .child(
            view()
                .min_w(px(0.))
                .px(px(10.))
                .pt(px(10.))
                .pb(px(24.))
                .gap(px(7.))
                .child(section(page, story, Band::Past))
                .child(section(page, story, Band::Current))
                .child(section(page, story, Band::Next)),
        )
}

fn section(page: Page, story: Memo<Story>, band: Band) -> impl IntoElement {
    let paragraph = computed(move || story.with(|s| band.paragraph(s).clone()));
    let note = computed(move || story.with(|s| band.note(s)));
    let current = band == Band::Current;
    let waiting = computed(move || {
        page.run.with(|r| {
            r.execution_state.is_held()
                || !page.description.with(|d| d.headline(r).requests.is_empty())
        })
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
                row = row.bg(move || {
                    if waiting.get() {
                        palette::status_warning_bg()
                    } else {
                        palette::status_running_bg()
                    }
                });
            }
            row.child(
                view()
                    .min_w(px(0.))
                    .w(px(120.))
                    .gap(px(4.))
                    .pt(px(4.))
                    .child(
                        text(band.name())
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
            .child(
                view()
                    .min_w(px(0.))
                    .flex_shrink(1.)
                    .flex_grow(1.)
                    .basis(px(370.))
                    .max_w(px(if current { 806. } else { 710. }))
                    .child(
                        text(move || paragraph.with(Paragraph::text))
                            .text_size(px(if current { 23. } else { 20. }))
                            .line_height(px(if current { 35. } else { 32. }))
                            .shrink_and_wrap()
                            .text_color(palette::text_primary()),
                    ),
            )
        },
    )
}
