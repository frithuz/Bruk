//! Operator actions precede the table. Each button owns the original
//! occurrence id, even when another actor starts work in parallel.
use super::*;
use factory_workflows::{
    RunStepStatus,
    run_description::{
        StepKey,
        headline::{Request, RequestKind},
        upcoming::RequestAhead,
    },
};
use nav::Selection;

#[derive(Clone, PartialEq)]
struct Pending {
    request: Request,
    target: Selection,
    title: String,
    since: Option<i64>,
    snapshot: bool,
}
impl Pending {
    fn new(r: &WorkflowRunViewData, d: &Description, request: Request) -> Self {
        let v = request.row.and_then(|row| d.at_row(row));
        let title = v
            .map(|v| v.title.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| request.text.clone());
        let since = v
            .and_then(|v| v.record(r))
            .and_then(|t| t.intervals.last())
            .filter(|i| {
                i.end.is_none()
                    && matches!(
                        (request.kind, i.wait),
                        (RequestKind::Review, Some(WaitingFor::Review))
                            | (RequestKind::Questions, Some(WaitingFor::Questions))
                            | (RequestKind::Permission, Some(WaitingFor::Permission))
                            | (RequestKind::Setup, Some(WaitingFor::Setup))
                    )
            })
            .map(|i| i.start.unix_ms);
        let target = match (&request.kind, &request.id) {
            (RequestKind::Review, Some(id)) => Selection::Gate(id.clone()),
            _ => v
                .map(|v| Selection::Visit(v.id.clone()))
                .unwrap_or_else(|| Selection::Step(StepKey::Path(request.path.clone()))),
        };
        let snapshot = request.kind == RequestKind::Review
            && request
                .id
                .as_ref()
                .is_some_and(|id| r.facts.changes.gates.contains_key(id));
        Self {
            request,
            target,
            title,
            since,
            snapshot,
        }
    }
    fn key(&self) -> String {
        format!(
            "time-request-{:?}-{:?}-{:?}",
            self.request.kind, self.request.row, self.request.id
        )
    }
    fn button(&self) -> &'static str {
        match self.request.kind {
            RequestKind::Questions => "Answer",
            RequestKind::Review if self.snapshot => "Look at the change",
            RequestKind::Review => "Review",
            RequestKind::Setup => "Check setup",
            RequestKind::Permission => "Answer in Inbox",
        }
    }
    fn open(&self) {
        match (&self.request.kind, &self.request.id) {
            (RequestKind::Review, Some(id)) if self.snapshot => {
                nav::select(Some(self.target.clone()));
                nav::open(Screen::Changes(Some(id.clone())));
            }
            (RequestKind::Questions, Some(round)) => {
                nav::inspect(self.target.clone());
                nav::focus_answer(round);
            }
            (RequestKind::Permission, Some(prompt)) => store::open_inbox_for_request(prompt),
            _ => nav::inspect(self.target.clone()),
        }
    }
}
fn action(p: ReadSignal<Pending>, active: inspector::RequestFocus) -> View {
    let anchor = active.anchor(p.with_untracked(Pending::key));
    let label = move || p.with(Pending::button);
    view()
        .min_w(px(0.))
        .gap(px(9.))
        .flex_row()
        .flex_wrap()
        .items_center()
        .child(
            text(move || {
                p.with(|p| {
                    let since = p
                        .since
                        .map(|ms| format!(" · Since {}", clock::full(ms)))
                        .unwrap_or_default();
                    format!("Now · {}{since}", p.title)
                })
            })
            .shrink_and_wrap()
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(px(14.))
            .text_color(palette::text_primary()),
        )
        .child(
            button()
                .test_id("rp-time-request")
                .element_ref(&anchor)
                .rounded(px(6.))
                .p(px(6.))
                .max_w(relative(1.))
                .hover(|s| s.bg(palette::card_bg()))
                .accessibility_label(move || {
                    Some(SharedString::from(
                        p.with(|p| format!("{} · {}", p.button(), p.title)),
                    ))
                })
                .on_press(move || p.with_untracked(Pending::open))
                .child(
                    text(label)
                        .text_size(px(14.))
                        .text_color(palette::accent_text())
                        .underline()
                        .shrink_and_wrap(),
                ),
        )
}
fn conversation(r: &WorkflowRunViewData, d: &Description) -> Option<String> {
    for v in &d.visits {
        if v.status != RunStepStatus::Running {
            continue;
        }
        if let StepKey::Path(path) = &d.steps[v.step].key
            && let Some(card) = d.card(r, v)
            && card
                .invocations
                .iter()
                .any(|c| c.conversation && Some(c.id.as_str()) == path.id())
        {
            return Some(v.actor.clone().unwrap_or_else(|| "The agent".into()));
        }
    }
    let next = d.upcoming.steps.iter().find(|n| n.conversation)?;
    Some(next.agent.clone().unwrap_or_else(|| "An agent".into()))
}

#[derive(Clone, PartialEq)]
struct Band {
    pending: Vec<Pending>,
    next: Option<RequestAhead>,
    questions: Option<String>,
    live: bool,
}
impl Band {
    fn read(page: Page) -> Self {
        page.description.with(|d| {
            page.run.with(|r| Self {
                pending: d
                    .headline(r)
                    .requests
                    .into_iter()
                    .map(|req| Pending::new(r, d, req))
                    .collect(),
                next: d.upcoming.next_request(r),
                questions: conversation(r, d),
                live: !r.execution_state.is_terminal(),
            })
        })
    }
}
pub(super) fn band(board: Board) -> impl IntoElement {
    let page = board.page;
    let band = computed(move || Band::read(page));
    let active = inspector::RequestFocus::watch(move || {
        band.with(|b| b.pending.iter().map(Pending::key).collect())
    });
    let required = computed(move || band.with(|b| !b.pending.is_empty() || b.next.is_some()));
    let idle = computed(move || band.with(|b| b.pending.is_empty()));
    when(
        move || band.with(|b| b.live),
        move || {
            view()
                .min_w(px(0.))
                .rounded(px(11.))
                .p(px(11.))
                .gap(px(6.))
                .test_id("rp-needed")
                .role(AccessibilityRole::Group)
                .bg(move || {
                    if required.get() {
                        palette::callout_amber_bg()
                    } else {
                        palette::subtle_surface_bg()
                    }
                })
                .child(
                    view()
                        .flex_row()
                        .gap(px(7.))
                        .items_center()
                        .child(view().accessibility_elements_hidden(true).child(dynamic(
                            move || {
                                if required.get() {
                                    icons::shield_approval(palette::warning_text()).into_element()
                                } else {
                                    icons::info_circle(palette::text_secondary()).into_element()
                                }
                            },
                        )))
                        .child(
                            text(move || {
                                if required.get() {
                                    "You’re needed"
                                } else {
                                    "No action needed right now"
                                }
                            })
                            .shrink_and_wrap()
                            .role(AccessibilityRole::Header)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .text_color(palette::text_primary()),
                        ),
                )
                .child(each(
                    move || band.with(|b| b.pending.clone()),
                    Pending::key,
                    move |p, _| action(p, active),
                ))
                .child(when(
                    move || idle.get() && required.get(),
                    move || future(board, band),
                ))
                .child(dynamic(move || {
                    let who = band.with(|b| b.questions.clone())?;
                    Some(inspector::body(format!(
                        "{who} may have questions as the work continues."
                    )))
                }))
        },
    )
}
fn future(board: Board, band: Memo<Band>) -> impl IntoElement {
    let text = computed(move || band.with(|b| b.next.clone()));
    let indent = move || {
        let c = board.columns.get();
        if c.side == 0. {
            return px(0.);
        }
        let slot = text.with(|r| {
            board.ahead.with(|a| {
                a.jobs
                    .iter()
                    .position(|job| r.as_ref().is_some_and(|r| r.path == job.path))
            })
        });
        let x = slot.map_or(0., |s| c.who + c.track + c.cell * s as f32 - 11.);
        px(x.min((c.who + c.track + c.side - 255.).max(0.)).max(0.))
    };
    view()
        .ml(indent)
        .min_w(px(0.))
        .pl(px(10.))
        .gap(px(3.))
        .border_l_1()
        .border_color(palette::warning_text())
        .child(dynamic(move || {
            let request = text.get()?;
            let key = StepKey::Path(request.path);
            Some(
                view()
                    .gap(px(3.))
                    .min_w(px(0.))
                    .test_id("rp-next-review")
                    .child(inspector::label(request.when))
                    .child(inspector::link(request.title, move || {
                        let count = board
                            .page
                            .description
                            .with_untracked(|d| d.step(&key).map_or(0, |s| s.visits.len()));
                        nav::inspect(Selection::Upcoming(key.clone(), count))
                    })),
            )
        }))
}
