//! Display just the selected occurrence. A dispatch can reuse a step
//! row, so never lend that row's current settings to a previous try.
use super::technical;
use super::*;
use chrono::{DateTime, Local};
use factory_workflows::{
    RunStepStatus as Status, StepTranscriptEntry as Entry,
    chart::diagram::Card,
    run_description::{EntryKey, StepKey, Visit, VisitId, headline::RequestKind},
};
use nav::Selection;

pub(super) fn link(
    title: impl Into<String>,
    action: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    let title = title.into();
    link_text(move || title.clone(), action)
}

pub(super) fn link_text(
    title: impl Fn() -> String + Clone + 'static,
    action: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    let label = title.clone();
    button()
        .accessibility_label(move || Some(SharedString::from(label())))
        .on_press(action)
        .self_start()
        .max_w(relative(1.))
        .rounded(px(5.))
        .px(px(2.))
        .py(px(3.))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(title)
                .shrink_and_wrap()
                .text_size(px(13.))
                .text_color(palette::accent_text()),
        )
}
pub(super) fn label(value: impl Into<String>) -> Text {
    text(value.into())
        .shrink_and_wrap()
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_primary())
}
pub(super) fn body(value: impl Into<String>) -> Text {
    text(value.into())
        .shrink_and_wrap()
        .text_size(px(13.))
        .text_color(palette::text_secondary())
}
fn section(title: &'static str) -> View {
    view().min_w(px(0.)).gap(px(5.)).child(label(title))
}

pub(super) fn live(status: Status) -> bool {
    matches!(
        status,
        Status::Running
            | Status::NeedsApproval
            | Status::WaitingForAnswers
            | Status::NeedsSignIn
            | Status::Paused
    )
}

pub(super) fn chosen<'a>(
    selected: &Option<Selection>,
    run: &WorkflowRunViewData,
    d: &'a Description,
) -> Option<&'a Visit> {
    match selected {
        Some(Selection::Visit(id)) => d.visit(id),
        Some(Selection::Upcoming(key, index)) => d.visits.get(*d.step(key)?.visits.get(*index)?),
        Some(Selection::Step(key)) => d.visits.get(*d.step(key)?.visits.last()?),
        Some(Selection::Gate(id)) => d.at_row(
            run.steps
                .iter()
                .position(|s| s.gate_id.as_ref() == Some(id))?,
        ),
        None => {
            let active = d.at_row(run.active_step_index);
            active
                .filter(|v| live(v.status))
                .or_else(|| d.visits.iter().find(|v| live(v.status)))
                .or(active)
                .or_else(|| d.visits.last())
        }
    }
}

#[derive(Clone, PartialEq, Eq, Default)]
struct Facts {
    status: String,
    title: String,
    good: bool,
    problem: bool,
    description: Vec<String>,
    shared: bool,
    provisional: bool,
    files: Vec<String>,
    who: Vec<String>,
    tries: Vec<(VisitId, String, bool)>,
    routes: Vec<String>,
    raw: Vec<String>,
    calls: Vec<(EntryKey, String)>,
    all: Option<(Activity, usize)>,
    row: Option<usize>,
    visit: Option<usize>,
}

impl Facts {
    fn new(page: Page) -> Self {
        let selected = page.selection.get();
        page.run.with(|r| {
            page.description.with(|d| {
                let mut facts = Self::default();
                let visit = chosen(&selected, r, d);
                let key = match &selected {
                    Some(Selection::Step(key) | Selection::Upcoming(key, _)) => Some(key),
                    _ => visit.map(|v| &d.steps[v.step].key),
                };
                if let Some(StepKey::Path(path)) = key {
                    facts.raw.push(format!("Workflow path · {path}"));
                    if let Some(chart) = &r.chart
                        && let Some((owner, card)) = chart.resolve(path)
                        && owner.ids().len() + 1 == path.ids().len()
                    {
                        facts.title = card.title.clone();
                        facts.raw.push(format!("Name in workflow · {}", card.title));
                        facts.status = "Not started".into();
                        facts.description.extend(card.description.clone());
                        if visit.is_none() {
                            if card.description.is_none()
                                && let Some(words) = &card.story.next
                            {
                                facts.description.push(format!("What it does · {words}"));
                            }
                            if let Some(next) = d.upcoming.steps.iter().find(|n| n.path == *path) {
                                if next.conditional() {
                                    facts.status = "Possible next step".into()
                                }
                                facts.description.extend(next.after_join.clone());
                                facts.description.extend(next.conditions.clone());
                                if next.conditions.is_empty()
                                    && next.after_join.is_none()
                                    && let Some(active) =
                                        d.at_row(r.active_step_index).filter(|v| live(v.status))
                                    && !active.parallel
                                    && next.lanes.is_empty()
                                {
                                    facts.description.push(format!("After “{}”", active.title));
                                }
                            }
                        }
                        let (_, scope) = chart.scope(&owner);
                        facts.routes(card, path.id(), &scope.cards);
                    }
                }
                if let Some(v) = visit {
                    facts.fill_visit(v, d, r);
                    // The step link includes all tries. A single call keeps its exact ID.
                    let mut calls = vec![];
                    for loc in &d.entries {
                        let Some(at) = loc.visit.and_then(|idx| d.visits.get(idx)) else {
                            continue;
                        };
                        if at.step != v.step {
                            continue;
                        }
                        if let Some(Entry::ToolCall {
                            record,
                            target,
                            verb,
                            status_text,
                            ..
                        }) = loc.get(r)
                        {
                            calls.push((
                                record.as_ref().map(|r| r.initial),
                                loc,
                                verb,
                                target,
                                status_text,
                            ));
                        }
                    }
                    if !calls.is_empty() {
                        let filter = Activity::Step(d.steps[v.step].key.clone());
                        facts.all = Some((filter, calls.len()));
                        calls.sort_by_key(|(order, ..)| *order);
                        facts.calls = calls
                            .into_iter()
                            .rev()
                            .take(2)
                            .map(|(_, loc, verb, target, status)| {
                                let owner = super::activity::children::owner(r, loc);
                                (
                                    loc.key.clone(),
                                    format!("{owner} {verb} {target}  {status}")
                                        .trim()
                                        .to_owned(),
                                )
                            })
                            .collect();
                    }
                } else if facts.title.is_empty() && selected.is_some() {
                    facts.title = "Step details not recorded".into();
                }
                facts
            })
        })
    }
    fn routes(&mut self, card: &Card, invoke: Option<&str>, cards: &[Card]) {
        for edge in &card.edges {
            if edge
                .invoke_id
                .as_deref()
                .is_some_and(|id| Some(id) != invoke)
            {
                continue;
            }
            let destinations = edge
                .targets
                .iter()
                .filter_map(|p| {
                    cards
                        .iter()
                        .find(|c| c.path == *p)
                        .map(|c| c.title.as_str())
                })
                .collect::<Vec<_>>()
                .join(" and ");
            let condition = edge.route_words().unwrap_or_else(|| {
                if edge.guard.is_some() || edge.guard_type.is_some() {
                    "If its condition is met"
                } else {
                    match edge.trigger.as_str() {
                        "onDone" => "On completion",
                        "onError" => "On failure",
                        _ => "Possible route",
                    }
                }
            });
            if !destinations.is_empty() {
                self.routes.push(format!("{condition} → {destinations}"))
            }
            if let Some(guard) = &edge.guard {
                self.raw
                    .push(format!("{} · {guard} → {destinations}", edge.trigger));
            }
        }
    }
    fn fill_visit(&mut self, v: &Visit, d: &Description, r: &WorkflowRunViewData) {
        self.visit = d.visits.iter().position(|at| at.id == v.id);
        self.status = v.label().into();
        self.good = self.status == "Done";
        self.problem = v.consequence.adverse
            || matches!(
                v.status,
                Status::Failed | Status::TimedOut | Status::Stopped
            );
        self.title = v.title.clone();
        self.row = d
            .at_row(v.row)
            .filter(|last| last.id == v.id)
            .map(|_| v.row);
        self.description.extend(v.consequence.route.clone());
        if let Some(reason) = &v.returned_by {
            self.description.push(format!("Returned by {reason}"))
        }
        if let Some(code) = v.consequence.exit_code {
            self.description.push(format!("Exit code {code}"))
        }
        if let Some(choice) = &v.consequence.choice {
            self.description.push(format!("Choice · {choice}"))
        }
        if let Some(delta) = v.files(r) {
            self.shared = delta.shared;
            self.provisional = delta.provisional;
            self.files = delta.files.iter().map(|f| f.path.clone()).collect();
        }
        self.who.extend(v.actor.clone());
        if let Some(record) = v.record(r) {
            if let Some(start) = record.started_ms.and_then(DateTime::from_timestamp_millis) {
                self.who.push(format!(
                    "Started {}",
                    start.with_timezone(&Local).format("%b %-d at %H:%M:%S")
                ));
            }
            if let Some(ms) = record.duration_ms {
                self.who.push(format!("Elapsed {}", duration(ms)))
            }
            for (title, item) in [
                ("Agent", &record.agent_name),
                ("Provider", &record.provider),
                ("Machine", &record.machine),
            ] {
                if !item.is_empty() {
                    self.raw.push(format!("{title} · {item}"))
                }
            }
        } else if let Some(time) = r.steps.get(v.row).and_then(|s| s.duration.as_ref()) {
            self.who.push(format!("Elapsed {time}"));
        }
        let attempts = &d.steps[v.step].visits;
        if attempts.len() > 1 {
            for i in attempts {
                let t = &d.visits[*i];
                let mut title = format!("{} · {}", t.occurrence(), t.label());
                if let Some(ms) = t.record(r).and_then(|rec| rec.duration_ms) {
                    title += &format!(" · {}", duration(ms));
                }
                self.tries.push((t.id.clone(), title, t.id == v.id));
            }
        }
    }
}
pub(super) fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    if ms < 1000 {
        format!("{ms} ms")
    } else if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds / 60) % 60)
    }
}

pub(super) fn details_heading() -> View {
    let anchor = focus("step-details");
    anchor.on_focus_in(move || reveal(anchor));
    view()
        .test_id("rp-step-details")
        .element_ref(&anchor)
        .role(AccessibilityRole::Header)
        .focusable(true)
        .focus_visible(factory_ui_common::controls::focus_ring)
        .min_w(px(0.))
        .rounded(px(5.))
}

fn title(f: &Facts) -> View {
    if f.title.is_empty() {
        return view().child(label("Step details"));
    }
    let mut title = view().min_w(px(0.)).gap(px(5.));
    if !f.status.is_empty() {
        let (color, icon) = if f.good {
            (
                palette::success_text(),
                icons::check(palette::success_text()),
            )
        } else if f.problem {
            (
                palette::destructive_text(),
                icons::alert_circle(palette::destructive_text()),
            )
        } else if f.status == "Waiting" {
            (
                palette::warning_text(),
                icons::shield_approval(palette::warning_text()),
            )
        } else {
            (
                palette::accent_text(),
                icons::clock_progress(14., palette::accent_text()),
            )
        };
        title = title.child(
            view()
                .gap(px(5.))
                .flex_row()
                .items_center()
                .child(view().accessibility_elements_hidden(true).child(icon))
                .child(label(f.status.clone()).text_color(color)),
        );
    }
    title = title.child(
        label(f.title.clone())
            .test_id("rp-selection-title")
            .text_size(px(18.)),
    );
    title
}

fn summary(f: &Facts, show_routes: bool) -> AnyElement {
    let mut col = view().gap(px(14.)).min_w(px(0.));
    if !f.title.is_empty() {
        let mut title = view().min_w(px(0.)).gap(px(5.));
        for line in &f.description {
            title = title.child(body(line.clone()))
        }
        col = col.child(title);
    }
    if !f.files.is_empty() {
        let mut files = section(if f.shared {
            "Shared work · writer uncertain"
        } else if f.provisional {
            "Files changed so far"
        } else {
            "Files changed"
        });
        for file in &f.files {
            files = files.child(
                text(file.clone())
                    .shrink_and_truncate_middle()
                    .selectable(true)
                    .app_class("font-mono")
                    .text_size(px(12.))
                    .text_color(palette::text_secondary()),
            )
        }
        col = col.child(files);
    }
    if !f.who.is_empty() {
        col = col.child(body(f.who.join(" · ")))
    }
    if !f.tries.is_empty() {
        let mut tries = section("Tries");
        for (idx, (id, title, current)) in f.tries.iter().enumerate() {
            let id = id.clone();
            let label = if *current {
                format!("Selected · {title}")
            } else {
                title.clone()
            };
            tries = tries.child(
                link(label, move || nav::inspect(Selection::Visit(id.clone())))
                    .test_id(&format!("rp-try-{idx}")),
            );
        }
        col = col.child(tries);
    }
    if show_routes && !f.routes.is_empty() {
        let mut routes = section("Where it can go");
        for route in &f.routes {
            routes = routes.child(body(route.clone()))
        }
        col = col.child(routes);
    }
    if let Some((target, n)) = &f.all {
        let mut calls = section(if f.tries.len() > 1 {
            "Latest tool calls across tries"
        } else {
            "Latest tool calls"
        })
        .test_id("rp-latest");
        for (key, title) in &f.calls {
            let key = key.clone();
            calls = calls.child(
                button()
                    .accessibility_label(title.clone())
                    .element_ref(&focus(format!("latest-{key:?}").as_str()))
                    .py(px(3.))
                    .on_press(move || nav::open(Screen::Activity(Activity::Entry(key.clone()))))
                    .child(
                        text(title.clone())
                            .shrink_and_truncate_middle()
                            .app_class("font-mono")
                            .text_size(px(12.))
                            .text_color(palette::accent_text()),
                    ),
            );
        }
        let target = target.clone();
        let title = if *n == 1 {
            "Show 1 tool call".into()
        } else {
            format!("Show all {n} tool calls")
        };
        col = col.child(
            calls.child(
                link(title, move || nav::open(Screen::Activity(target.clone())))
                    .test_id("rp-all-calls")
                    .element_ref(&focus("all-calls")),
            ),
        );
    }
    col.into_element()
}

fn technical(page: Page, facts: Memo<Facts>) -> impl IntoElement {
    let open = signal(
        page.id
            .with_untracked(|id| nav::recall(id, |m| m.folds.contains("technical"))),
    );
    view()
        .gap(px(10.))
        .pt(px(9.))
        .border_t_1()
        .border_color(palette::divider_color())
        .child(
            button()
                .test_id("rp-technical")
                .accessibility_label("Technical details")
                .expanded(move || Some(open.get()))
                .py(px(5.))
                .flex_row()
                .items_center()
                .gap(px(5.))
                .on_press(move || {
                    open.set(!open.get());
                    page.id.with_untracked(|id| {
                        nav::remember(id, |m| {
                            if open.get() {
                                m.folds.insert("technical".into());
                            } else {
                                m.folds.remove("technical");
                            }
                        })
                    });
                })
                .child(
                    text(move || if open.get() { "▾" } else { "▸" })
                        .text_color(palette::text_secondary()),
                )
                .child(label("Technical details")),
        )
        .child(when(
            move || open.get(),
            move || {
                view()
                    .gap(px(14.))
                    .min_w(px(0.))
                    .child(technical::run_details_section())
                    .child(dynamic(move || {
                        page.run.with(|r| {
                            facts.with(|facts| {
                                let mut col = view().gap(px(12.)).min_w(px(0.));
                                for raw in &facts.raw {
                                    col = col.child(body(raw.clone()).selectable(true))
                                }
                                if let Some(visit) = facts.visit
                                    && let Some(children) = page
                                        .description
                                        .with(|d| super::activity::children::links(r, d, visit))
                                {
                                    col = col.child(children);
                                }
                                if let Some(i) = facts.row
                                    && let Some(step) = r.steps.get(i)
                                {
                                    col = col.child(label(format!(
                                        "Step {} · {}",
                                        step.number, step.title
                                    )));
                                    let agent = &step.agent;
                                    if step.step_kind == "agent_task"
                                        || [
                                            &agent.agent_name,
                                            &agent.provider,
                                            &agent.model,
                                            &agent.sandbox,
                                            &agent.config,
                                            &agent.approvals,
                                        ]
                                        .iter()
                                        .any(|s| !s.is_empty())
                                    {
                                        col = col
                                            .child(technical::inspector_agent_section(step, r, i));
                                    }
                                    let git = &step.git;
                                    if [
                                        &git.branch,
                                        &git.machine,
                                        &git.mode_badge,
                                        &git.working_dir,
                                        &git.checkout,
                                    ]
                                    .iter()
                                    .any(|s| !s.is_empty())
                                    {
                                        col = col.child(technical::inspector_git_section(step));
                                    }
                                    let p = &step.progress;
                                    if p.loop_label.is_some()
                                        || p.exit_when.is_some()
                                        || !p.elapsed.is_empty()
                                        || !p.tokens.is_empty()
                                        || p.cost_micros > 0
                                    {
                                        col =
                                            col.child(technical::inspector_progress_section(step));
                                    }
                                    if !step.inputs.is_empty() {
                                        col = col.child(technical::inspector_inputs_section(step))
                                    }
                                    if !step.outputs.is_empty() {
                                        col = col.child(technical::inspector_outputs_section(step))
                                    }
                                }
                                if r.usage.tokens > 0
                                    || r.usage.spent_micros > 0
                                    || r.usage.cost_unreported
                                {
                                    col = col.child(technical::run_usage_card(r))
                                }
                                col.into_element()
                            })
                        })
                    }))
                    .child(factory_ui_common::audit::panel(
                        store::audit::active_run_id,
                        move || page.run.with(|r| Some(r.execution_state)),
                    ))
            },
        ))
}

pub(super) fn panel(page: Page, id: &str) -> impl IntoElement + use<> {
    let id = id.to_owned();
    let change = computed(move || match page.screen.get() {
        Screen::Changes(gate) => Some(gate),
        _ => None,
    });
    dynamic(move || match change.get() {
        Some(gate) => super::change::side(page, gate).into_element(),
        None => step_panel(page, &id).into_element(),
    })
}

fn step_panel(page: Page, id: &str) -> impl IntoElement + use<> {
    let facts = computed(move || Facts::new(page));
    let row = computed(move || facts.with(|f| f.row));
    view()
        .test_id("wf-inspector-panel")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .bg(palette::card_bg())
        .child(
            remembered_scroll(id, "inspector").child(
                view()
                    .test_id("rp-explanation")
                    .min_w(px(0.))
                    .p(px(16.))
                    .gap(px(14.))
                    .child(
                        details_heading()
                            .label(move || {
                                facts.with(|f| {
                                    if f.title.is_empty() {
                                        "Step details".to_string()
                                    } else {
                                        format!("Step details, {}, {}", f.title, f.status)
                                    }
                                })
                            })
                            .child(dynamic(move || facts.with(title))),
                    )
                    .child(when(
                        move || page.selection.with(Option::is_some),
                        || {
                            link("Back to what’s happening now", || nav::select(None))
                                .test_id("rp-follow")
                        },
                    ))
                    .child(dynamic(move || {
                        facts.with(|f| summary(f, page.screen.get() != Screen::Main(Main::Route)))
                    }))
                    .child(super::timeline::inspector_line(page))
                    .child(super::route::details(page))
                    .child(review::requests(page, row))
                    .child(factory_ui_common::module_slots::module_inspector_panels())
                    .child(technical(page, facts)),
            ),
        )
}

/// Keep a request under the keyboard while its neighbors change.
/// If it closes, move to another request without selecting or
/// answering it. The same rule applies to the Timeline action band.
#[derive(Clone, Copy)]
pub(super) struct RequestFocus(Signal<Option<String>>);

impl RequestFocus {
    pub(super) fn watch(keys: impl Fn() -> Vec<String> + 'static) -> Self {
        let active = signal(None::<String>);
        effect(move || {
            let keys = keys();
            if let Some(old) = active.get_untracked()
                && !keys.contains(&old)
                && nav::arrival().2.is_none()
            {
                active.set(None);
                let next = keys
                    .into_iter()
                    .next()
                    .map(nav::Focus::Named)
                    .unwrap_or_else(|| {
                        nsh_core::element::untracked(|| nav::start_of(&nav::screen()))
                    });
                nav::request_focus(next);
            }
        });
        Self(active)
    }

    pub(super) fn anchor(self, key: String) -> ElementRef {
        let anchor = in_view(key.as_str());
        anchor.on_focus_in(move || {
            self.0.set(Some(key.clone()));
            reveal(anchor);
        });
        anchor.on_focus_out(move || self.0.set(None));
        anchor
    }
}

/// Requests must remain reachable independently of inspector visibility.
/// Include concurrent jobs here too so following live work is a choice.
pub(super) fn requests(page: Page) -> impl IntoElement {
    let choices = computed(move || {
        page.description.with(|d| {
            page.run.with(|r| {
                // The saved rows still describe the work before the interruption.
                // None is a live job until recovery.
                if r.execution_state == RunExecutionState::Interrupted {
                    return vec![];
                }
                let mut buttons = vec![];
                let mut requested = vec![];
                for request in d.headline(r).requests {
                    let v = request.row.and_then(|row| d.at_row(row));
                    let mut label = request.text;
                    if let Some(v) = v {
                        label += &format!(" · {}", v.title);
                        requested.push(v.row);
                    }
                    // An active try can start waiting without changing
                    // its place under the keyboard. A try may have several
                    // independent permission prompts at once.
                    let key = match v {
                        Some(v) if request.kind != RequestKind::Permission => {
                            format!("job-{:?}", v.id)
                        }
                        _ => format!(
                            "request-{:?}-{:?}-{:?}-{}",
                            request.kind, request.row, request.id, request.path
                        ),
                    };
                    let select = match (request.kind, request.id) {
                        (RequestKind::Review, Some(gate)) => Selection::Gate(gate),
                        _ => v
                            .map(|v| Selection::Visit(v.id.clone()))
                            .unwrap_or_else(|| Selection::Step(StepKey::Path(request.path))),
                    };
                    // The Timeline has a per-occurrence action band.
                    if page.screen.get() != Screen::Main(Main::Timeline) {
                        buttons.push((key, label, select));
                    }
                }
                let other = d
                    .visits
                    .iter()
                    .filter(|v| {
                        live(v.status)
                            && !requested.contains(&v.row)
                            && !r
                                .steps
                                .get(v.row)
                                .and_then(|s| s.gate_id.as_ref())
                                .is_some_and(|id| r.facts.queued_reviews.contains_key(id))
                    })
                    .collect::<Vec<_>>();
                if buttons.len() + other.len() > 1 {
                    buttons.extend(other.into_iter().map(|v| {
                        (
                            format!("job-{:?}", v.id),
                            format!("{} · {}", v.label(), v.title),
                            Selection::Visit(v.id.clone()),
                        )
                    }))
                }
                buttons
            })
        })
    });
    let active = RequestFocus::watch(move || {
        choices.with(|v| v.iter().map(|(k, _, _)| k.clone()).collect())
    });
    when(
        move || choices.with(|v| !v.is_empty()),
        move || {
            view()
                .test_id("rp-requests")
                .gap(px(8.))
                .min_w(px(0.))
                .flex_row()
                .flex_wrap()
                .px(px(18.))
                .py(px(4.))
                .child(each(
                    move || choices.get(),
                    |(k, _, _)| k.clone(),
                    move |item, _| {
                        let anchor = active.anchor(item.with_untracked(|(key, _, _)| key.clone()));
                        let title = move || item.with(|(_, label, _)| label.clone());
                        link_text(title, move || {
                            let to = item.with_untracked(|(_, _, to)| to.clone());
                            if matches!(page.screen.get_untracked(), Screen::Changes(_)) {
                                if let Selection::Gate(id) = to {
                                    nav::open(Screen::Changes(Some(id)));
                                    return;
                                }
                                nav::open(Screen::Main(nav::main_view()));
                            }
                            nav::inspect(to)
                        })
                        .element_ref(&anchor)
                        .test_id("rp-request")
                    },
                ))
        },
    )
}
