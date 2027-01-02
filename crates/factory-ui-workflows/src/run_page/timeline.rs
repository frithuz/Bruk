//! Keep visual placement separate from reading order. Each measured
//! piece is a native button keyed by occurrence and interval, even as
//! the time scale, text, selection or stack height changes.
use super::*;
use factory_types::current_unix_millis;
use factory_workflows::{
    run_description::{
        Visit, VisitId,
        timeline::{Actor, Axis, Bar, Key, Placement, Row, Timeline},
    },
    run_facts::WaitingFor,
};
mod ahead;
mod attention;
mod bars;
mod clock;
mod history;
pub(super) use history::inspector_line;
mod others;

#[derive(Clone, Copy, PartialEq)]
struct Columns {
    who: f32,
    track: f32,
    side: f32,
    cell: f32,
}
impl Columns {
    fn new(width: f32, jobs: usize, has_time: bool) -> Self {
        let who = if width < 425. { width } else { 116. };
        let n = jobs.max(1) as f32;
        let inline = jobs > 0 && has_time && width >= 590. && width >= n * 96. + 335.;
        let per = if inline {
            n
        } else {
            n.min((width / 151.).floor().max(1.))
        };
        let cell = if inline {
            (width * 0.48 / n).clamp(96., 171.).floor()
        } else {
            (width / per).floor().min(214.)
        };
        let side = if inline { cell * n } else { 0. };
        let track = if who == width {
            width
        } else {
            width - who - side
        };
        Self {
            who,
            track,
            side,
            cell,
        }
    }
}
#[derive(Clone, Copy)]
struct Board {
    page: Page,
    time: Memo<Arc<Timeline>>,
    columns: Memo<Columns>,
    ahead: Memo<Arc<ahead::Ahead>>,
    others: Memo<nav::others::Comparison>,
}
impl Board {
    fn for_run(page: Page, width: Signal<i32>) -> Self {
        let start = page
            .id
            .with_untracked(|id| nav::started_at(id))
            .and_then(|n| n.checked_mul(1000));
        let now = signal(current_unix_millis());
        let live = computed(move || page.run.with(|r| !r.execution_state.is_terminal()));
        effect(move || {
            if live.get() {
                spawn(async move {
                    loop {
                        timer(std::time::Duration::from_secs(1)).await;
                        now.set(current_unix_millis());
                    }
                });
            }
        });
        let others = computed(move || {
            if live.get() {
                page.id.with(|id| nav::others::compare(id))
            } else {
                nav::others::Comparison::default()
            }
        });
        let earliest =
            computed(move || others.with(|c| c.rows.iter().filter_map(|row| row.started).min()));
        let time = computed(move || {
            page.run.with(|r| {
                let now = now.get();
                let mut t = page.description.with(|d| Timeline::new(r, d, start, now));
                if let Some(a) = &mut t.axis
                    && a.last == now
                    && let Some(at) = earliest.get()
                {
                    a.compare_since(at);
                }
                Arc::new(t)
            })
        });
        let ahead = computed(move || {
            page.description
                .with(|d| time.with(|t| Arc::new(ahead::Ahead::new(d, t))))
        });
        let columns = computed(move || {
            Columns::new(
                width.get().max(120) as f32,
                ahead.with(|a| a.jobs.len()),
                time.with(|t| t.axis.is_some()),
            )
        });
        Self {
            page,
            time,
            columns,
            ahead,
            others,
        }
    }
    fn visit<R>(self, i: usize, f: impl FnOnce(&Visit) -> R) -> Option<R> {
        self.page.description.with(|d| d.visits.get(i).map(f))
    }
    fn select(self, id: &VisitId) {
        nav::inspect(nav::Selection::Visit(id.clone()))
    }
    fn selected(self, id: &VisitId) -> bool {
        let selection = self.page.selection.get();
        selection.is_some()
            && self.page.description.with(|d| {
                self.page
                    .run
                    .with(|r| inspector::chosen(&selection, r, d).is_some_and(|v| &v.id == id))
            })
    }
}

pub(super) fn panel(page: Page) -> impl IntoElement {
    let width = signal(640);
    let board = Board::for_run(page, width);
    let has_time = computed(move || board.time.with(|t| t.axis.is_some()));
    remembered_scroll(&page.id.get_untracked(), "timeline")
        .test_id("rp-timeline-scroll")
        .child(
            view()
                .min_w(px(0.))
                .mx(px(18.))
                .py(px(8.))
                .gap(px(10.))
                .on_layout(move |b: &Bounds<Points>| {
                    let w = b.size.width.0.floor() as i32;
                    if w > 0 && w != width.get_untracked() {
                        width.set(w);
                    }
                })
                .child(attention::band(board))
                .child(when(
                    move || has_time.get(),
                    move || {
                        view()
                            .min_w(px(0.))
                            .child(
                                inspector::label("Recorded work")
                                    .role(AccessibilityRole::Header)
                                    .test_id("rp-time-heading"),
                            )
                            .child(table(board))
                    },
                ))
                .child(when(
                    move || !has_time.get(),
                    move || {
                        view()
                            .gap(px(6.))
                            .child(
                                inspector::label("Times weren’t recorded for this run")
                                    .role(AccessibilityRole::Header),
                            )
                            .child(dynamic(move || {
                                inspector::body(clock::through(board, true))
                            }))
                    },
                ))
                .child(ahead::below(board))
                .child(history::below(board))
                .child(clock::notes(board))
                .child(untimed(board))
                .child(others::section(board)),
        )
}

fn table(board: Board) -> View {
    view()
        .min_w(px(0.))
        .role(AccessibilityRole::Table)
        .label("Recorded work by actor")
        .test_id("rp-time-table")
        .child(clock::header(board))
        .child(each(
            move || board.time.with(|t| t.rows.clone()),
            |r: &Row| r.actor.clone(),
            move |r, _| {
                let actor = r.with_untracked(|r| r.actor.clone());
                let name = actor.label();
                view()
                    .role(AccessibilityRole::Row)
                    .test_id("rp-time-row")
                    .flex_row()
                    .flex_wrap()
                    .min_w(px(0.))
                    .border_t_1()
                    .border_color(palette::gridline_color())
                    .child(
                        view()
                            .role(AccessibilityRole::Cell)
                            .w(move || px(board.columns.get().who))
                            .pr(px(8.))
                            .py(px(9.))
                            .justify_center()
                            .child(inspector::label(name).test_id("rp-time-actor")),
                    )
                    .child(bars::plot(board, r))
                    .child(ahead::cell(board, Some(actor)))
            },
        ))
        .child(ahead::new_actors(board))
        .child(history::inline(board))
        .border_b_1()
        .border_color(palette::gridline_color())
}

fn untimed(board: Board) -> impl IntoElement {
    let rows = computed(move || {
        board.time.with(|t| {
            t.untimed
                .iter()
                .filter_map(|u| {
                    board.visit(u.visit, |v| {
                        let length = board
                            .page
                            .run
                            .with(|r| {
                                let t = v.record(r)?;
                                t.duration_ms
                                    .map(|ms| format!(" · {}", inspector::duration(ms)))
                                    .or_else(|| {
                                        t.active_ms.filter(|_| t.outcome.is_some()).map(|ms| {
                                            format!(" · {} working", inspector::duration(ms))
                                        })
                                    })
                            })
                            .unwrap_or_default();
                        let who = v
                            .actor
                            .as_ref()
                            .map(|s| format!(" · {s}"))
                            .unwrap_or_default();
                        (
                            v.id.clone(),
                            format!(
                                "{} · Try {}{who} · {}{length} · {}",
                                v.title,
                                v.ordinal,
                                v.label(),
                                u.reason.text()
                            ),
                        )
                    })
                })
                .collect::<Vec<_>>()
        })
    });
    when(
        move || !rows.with(Vec::is_empty),
        move || {
            view()
                .min_w(px(0.))
                .gap(px(6.))
                .test_id("rp-untimed")
                .child(inspector::label("Outside the time scale").role(AccessibilityRole::Header))
                .child(each(
                    move || rows.get(),
                    |(key, _): &(VisitId, String)| key.clone(),
                    move |row, _| {
                        let id = row.with_untracked(|(id, _)| id.clone());
                        let anchor = in_view(format!("untimed-{id:?}").as_str());
                        anchor.on_focus_in(move || reveal(anchor));
                        let label = move || row.with(|(_, label)| label.clone());
                        let chosen = id.clone();
                        button()
                            .test_id("rp-untimed-try")
                            .element_ref(&anchor)
                            .self_start()
                            .max_w(relative(1.))
                            .rounded(px(6.))
                            .p(px(5.))
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .selected(move || board.selected(&chosen))
                            .on_press(move || board.select(&id))
                            .accessibility_label(move || Some(SharedString::from(label())))
                            .child(
                                text(label)
                                    .shrink_and_wrap()
                                    .text_size(px(14.))
                                    .text_color(palette::accent_text())
                                    .underline(),
                            )
                    },
                ))
        },
    )
}
