//! The dependency order comes from the saved machine. Nothing in this
//! area is positioned by elapsed time or a duration from another run.
use super::*;
use factory_workflows::{
    NodePath,
    run_description::{StepKey, upcoming::Next},
};

const LIMIT: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Job {
    pub path: NodePath,
    pub title: String,
    pub kind: Option<String>,
    pub actor: Option<Actor>,
    pub who: String,
    pub why: String,
    pub visits: usize,
    pub slot: usize,
}
impl Job {
    pub fn target(&self) -> nav::Selection {
        nav::Selection::Upcoming(StepKey::Path(self.path.clone()), self.visits)
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Ahead {
    pub jobs: Vec<Job>,
    pub loops: Vec<String>,
    pub more: usize,
    pub first_hidden: Option<nav::Selection>,
}
fn match_actor(next: &Next, rows: &[Row]) -> (Option<Actor>, String) {
    let label = match next.src.as_str() {
        "bruk.agent" => next.agent.as_deref().unwrap_or("Agent"),
        "bruk.gate" => "You",
        "bruk.shell" => "Machine",
        s if s.starts_with("bruk.") => "Bruk",
        _ => "Module",
    };
    let mut possible = rows
        .iter()
        .filter(|row| match (next.src.as_str(), &row.actor) {
            ("bruk.gate", Actor::You) => true,
            ("bruk.shell", Actor::Machine(host)) => host == "This Mac",
            (
                "bruk.agent",
                Actor::Agent {
                    configured: Some(id),
                    ..
                },
            ) => !id.contains('[') && next.agent.as_ref() == Some(id),
            (s, Actor::Bruk) => {
                !matches!(s, "bruk.gate" | "bruk.agent" | "bruk.shell")
                    && !s.starts_with("composite/")
            }
            _ => false,
        });
    if let Some(row) = possible.next()
        && possible.next().is_none()
    {
        return (Some(row.actor.clone()), row.actor.label());
    }
    (None, label.to_string())
}
fn reason(next: &Next) -> String {
    let mut words = vec![];
    if let Some(path) = next.lanes.last() {
        words.push(match path.id() {
            Some(lane) => format!("In parallel · {lane}"),
            None => "In parallel".into(),
        });
    }
    words.extend(next.after_join.clone());
    if next.conditional() {
        words.push(if next.conditions.is_empty() {
            "Possible step".into()
        } else {
            "Conditional".into()
        });
    }
    if !next.conditions.is_empty() {
        words.push(next.conditions.join(" or "));
    }
    words.join(" · ")
}

impl Ahead {
    pub fn new(d: &Description, t: &Timeline) -> Self {
        let mut result = Self::default();
        for next in d.upcoming.steps.iter().filter(|n| n.src != "bruk.fail") {
            let key = StepKey::Path(next.path.clone());
            let visits = d.step(&key).map_or(0, |s| s.visits.len());
            if result.jobs.len() == LIMIT {
                result.more += 1;
                result
                    .first_hidden
                    .get_or_insert(nav::Selection::Upcoming(key, visits));
                continue;
            }
            let (actor, who) = match_actor(next, &t.rows);
            result.jobs.push(Job {
                title: next.title.clone(),
                kind: next.step_kind.clone(),
                path: next.path.clone(),
                actor,
                who,
                visits,
                slot: result.jobs.len(),
                why: reason(next),
            });
        }
        for repeat in &d.upcoming.loops {
            if repeat.remaining == Some(0) {
                continue;
            }
            let mut text = format!("The workflow can return to “{}”", repeat.destination);
            if let Some(condition) = &repeat.condition {
                text.push_str(&format!(" — {condition}"));
            }
            if !result.loops.contains(&text) {
                result.loops.push(text);
            }
        }
        result
    }
}

fn card(board: Board, job: ReadSignal<Job>, show_who: bool) -> impl IntoElement {
    let anchor = in_view(format!("upcoming-{}", job.with_untracked(|j| j.path.clone())).as_str());
    anchor.on_focus_in(move || reveal(anchor));
    let selected = computed(move || board.page.selection.get() == Some(job.with(Job::target)));
    let title = move || job.with(|j| j.title.clone());
    let notes = move || {
        job.with(|j| {
            let mut parts = vec![];
            if show_who {
                parts.push(j.who.as_str());
            }
            if !j.why.is_empty() {
                parts.push(j.why.as_str());
            }
            parts.join(" · ")
        })
    };
    button()
        .test_id("rp-upcoming")
        .element_ref(&anchor)
        .w(move || px(board.columns.get().cell - 8.))
        .min_h(px(55.))
        .rounded(px(8.))
        .border_2()
        .border_dashed()
        .border_color(move || {
            if selected.get() {
                palette::focus_ring()
            } else {
                palette::text_secondary()
            }
        })
        .bg(move || {
            if selected.get() {
                palette::card_selected_bg()
            } else {
                palette::card_bg()
            }
        })
        .hover(|s| s.border_color(palette::accent_text()))
        .selected(move || selected.get())
        .accessibility_label(move || {
            Some(SharedString::from(job.with(|j| {
                [j.title.as_str(), &j.who, &j.why]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(". ")
            })))
        })
        .on_press(move || nav::inspect(job.with_untracked(Job::target)))
        .child(
            view()
                .min_w(px(0.))
                .p(px(7.))
                .gap(px(3.))
                .accessibility_elements_hidden(true)
                .child(
                    text(title)
                        .number_of_lines(4u32)
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary())
                        .shrink_and_wrap(),
                )
                .child(when(
                    move || !notes().is_empty(),
                    move || {
                        text(notes)
                            .number_of_lines(4u32)
                            .text_size(px(13.))
                            .text_color(palette::text_secondary())
                            .shrink_and_wrap()
                    },
                )),
        )
}
pub(super) fn heading() -> impl IntoElement {
    inspector::label("What’s next")
        .test_id("rp-ahead-title")
        .role(AccessibilityRole::Header)
}
pub(super) fn column(board: Board) -> impl IntoElement {
    when(
        move || board.columns.get().side > 0.,
        move || {
            view()
                .w(move || px(board.columns.get().side))
                .min_w(px(0.))
                .px(px(8.))
                .py(px(5.))
                .role(AccessibilityRole::ColumnHeader)
                .bg(palette::subtle_surface_bg())
                .child(heading())
        },
    )
}

pub(super) fn cell(board: Board, who: Option<Actor>) -> impl IntoElement {
    let show_who = who.is_none();
    let slots = computed(move || {
        board.ahead.with(|a| {
            a.jobs
                .iter()
                .filter(|j| j.actor == who)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    when(
        move || board.columns.get().side > 0.,
        move || {
            view()
                .role(AccessibilityRole::Cell)
                .flex_row()
                .items_center()
                .py(px(5.))
                .w(move || px(board.columns.get().side))
                .bg(palette::subtle_surface_bg())
                .child(each(
                    move || slots.get(),
                    |j: &Job| j.path.clone(),
                    move |job, _| {
                        let skipped = move || {
                            slots.with(|jobs| {
                                let slot = job.with(|j| j.slot);
                                let previous = jobs
                                    .iter()
                                    .rev()
                                    .find(|s| s.slot < slot)
                                    .map_or(0, |s| s.slot + 1);
                                slot.saturating_sub(previous)
                            })
                        };
                        view()
                            .mx(px(4.))
                            .ml(move || px(4. + skipped() as f32 * board.columns.get().cell))
                            .child(card(board, job, show_who))
                    },
                ))
        },
    )
}

pub(super) fn new_actors(board: Board) -> impl IntoElement {
    when(
        move || {
            board.columns.get().side > 0.
                && board
                    .ahead
                    .with(|a| a.jobs.iter().any(|j| j.actor.is_none()))
        },
        move || {
            view()
                .role(AccessibilityRole::Row)
                .test_id("rp-new-actors")
                .flex_row()
                .child(
                    view()
                        .role(AccessibilityRole::Cell)
                        .w(move || px(board.columns.get().who + board.columns.get().track))
                        .pr(px(8.))
                        .justify_center()
                        .child(inspector::body("New or unassigned work")),
                )
                .child(cell(board, None))
        },
    )
}

fn stacked(board: Board) -> impl IntoElement {
    let jobs = computed(move || board.ahead.with(|a| a.jobs.clone()));
    when(
        move || board.columns.get().side == 0. && !jobs.with(Vec::is_empty),
        move || {
            view()
                .bg(palette::subtle_surface_bg())
                .py(px(8.))
                .gap(px(6.))
                .min_w(px(0.))
                .child(heading())
                .child(view().min_w(px(0.)).flex_row().flex_wrap().child(each(
                    move || jobs.get(),
                    |j: &Job| j.path.clone(),
                    move |job, _| view().p(px(4.)).child(card(board, job, true)),
                )))
        },
    )
}
fn notes(board: Board) -> impl IntoElement {
    dynamic(move || {
        let mut notes = view().gap(px(5.));
        let a = board.ahead.get();
        for line in &a.loops {
            notes = notes.child(inspector::body(line));
        }
        if let Some(target) = a.first_hidden.clone() {
            notes = notes.child(
                inspector::link(format!("See {} more on the Route map", a.more), move || {
                    batch(|| {
                        nav::select(Some(target.clone()));
                        nav::switch(Main::Route);
                    });
                })
                .test_id("rp-more-stops"),
            );
        }
        notes
    })
}
pub(super) fn below(board: Board) -> impl IntoElement {
    const ORDER: &str =
        "Upcoming work shows order and dependencies without a time scale. The route can change.";
    when(
        move || {
            board
                .ahead
                .with(|a| !a.jobs.is_empty() || !a.loops.is_empty())
        },
        move || {
            view()
                .min_w(px(0.))
                .gap(px(7.))
                .test_id("rp-ahead")
                .child(stacked(board))
                .child(inspector::body(ORDER))
                .child(notes(board))
        },
    )
}
