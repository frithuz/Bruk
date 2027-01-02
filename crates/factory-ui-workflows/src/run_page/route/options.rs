//! All alternatives, including direct failures and machine-only guards,
//! are readable from the stop even in a simplified drawing.
use super::*;

pub(in crate::run_page) fn details(page: Page) -> impl IntoElement {
    let current = computed(move || {
        if page.screen.get() == Screen::Main(Main::Route) {
            selected(page).or_else(|| active(page))
        } else {
            None
        }
    });
    let choices = computed(move || {
        let id = current.get()?;
        page.route.with(|p| {
            let mark = p.progress.marks.get(id)?;
            let mut rows = vec![];
            for (i, c) in p.outgoing(id) {
                let (title, to) = match &c.to {
                    Destination::Stop(id) => (
                        format!(
                            "{} {}",
                            if c.retry.is_some() { "Back to" } else { "To" },
                            p.stops[*id].title
                        ),
                        Some(p.stops[*id].key.clone()),
                    ),
                    Destination::Finish(_) => ("End of the run".into(), None),
                    Destination::Failure(_) => ("Ends in failure".into(), None),
                    Destination::State(s) => (format!("To {s}"), None),
                };
                let state = match p.progress.travel[i] {
                    Travel::Taken => "Taken",
                    Travel::Ahead => "Possible",
                    Travel::Bypassed => "Not needed this pass",
                    Travel::Unknown => "Not recorded",
                };
                let mut notes = vec![state.to_string()];
                if p.condition(c).is_some() {
                    notes.push(p.reason(c));
                }
                if let Some(n) = c.retry {
                    notes.push(p.loops[n].words());
                }
                for d in c.decisions.iter().map(|&i| &p.decisions[i]) {
                    notes.extend(d.effects.iter().cloned());
                }
                rows.push((title, to, notes.join(" · ")));
            }
            let prior = (mark.state == State::Skipped && mark.visits > 0).then(|| {
                format!(
                    "Not needed this pass · {} earlier {}",
                    mark.visits,
                    if mark.visits == 1 { "visit" } else { "visits" }
                )
            });
            let stop = &p.stops[id];
            let visits = page.description.with(|d| {
                if stop
                    .visits
                    .iter()
                    .all(|&i| d.steps[d.visits[i].step].key == stop.key)
                {
                    return Vec::new();
                }
                stop.visits
                    .iter()
                    .map(|&i| {
                        let v = &d.visits[i];
                        (
                            v.id.clone(),
                            format!("{} · {} · {}", v.title, v.occurrence(), v.label()),
                        )
                    })
                    .collect::<Vec<_>>()
            });
            Some((prior, rows, visits))
        })
    });
    dynamic(move || {
        let (prior, rows, visits) = choices.get()?;
        if prior.is_none() && rows.is_empty() && visits.is_empty() {
            return None;
        }
        let mut body = view().test_id("rp-connections").min_w(px(0.)).gap(px(6.));
        if !visits.is_empty() {
            body = body.child(inspector::label("Recorded visits"));
            for (id, title) in visits {
                body = body.child(
                    inspector::link(title, move || {
                        nav::inspect(nav::Selection::Visit(id.clone()))
                    })
                    .test_id("rp-saved-visit"),
                );
            }
        }
        if !rows.is_empty() {
            body = body.child(inspector::label("Routes from here"));
        }
        if let Some(previous) = prior {
            body = body.child(inspector::body(previous))
        }
        for (title, target, note) in rows {
            body = if let Some(key) = target {
                body.child(inspector::link(title, move || {
                    nav::inspect(nav::Selection::Step(key.clone()))
                }))
            } else {
                body.child(inspector::body(title).font_weight(FontWeight::SEMIBOLD))
            };
            body = body.child(inspector::body(note));
        }
        Some(body)
    })
}

pub(super) fn bypasses(page: Page) -> impl IntoElement {
    let n = computed(move || page.route.with(|p| p.bypasses.len()));
    let id = page.id.get_untracked();
    let open = signal(nav::recall(&id, |m| m.folds.contains("route-skips")));
    let anchor = in_view("route-skips");
    anchor.on_focus_in(move || reveal(anchor));
    when(
        move || n.get() > 0,
        move || {
            view()
                .min_w(px(0.))
                .gap(px(4.))
                .child(
                    inspector::link_text(
                        move || {
                            let action = if open.get() { "Hide" } else { "Show" };
                            format!("{action} skipped routes ({})", n.get())
                        },
                        move || {
                            open.update(|v| *v = !*v);
                            nav::remember(&page.id.get_untracked(), |m| {
                                if open.get_untracked() {
                                    m.folds.insert("route-skips".into());
                                } else {
                                    m.folds.remove("route-skips");
                                }
                            });
                        },
                    )
                    .expanded(move || Some(open.get()))
                    .element_ref(&anchor)
                    .test_id("rp-skipped-routes"),
                )
                .child(when(
                    move || open.get(),
                    move || {
                        let skips = computed(move || {
                            page.route.with(|p| {
                                page.description.with(|d| {
                                    p.bypasses
                                        .iter()
                                        .map(|&i| {
                                            let v = &d.visits[i];
                                            (
                                                v.id.clone(),
                                                format!("{} · {}", v.title, v.occurrence()),
                                            )
                                        })
                                        .collect::<Vec<_>>()
                                })
                            })
                        });
                        each(
                            move || skips.get(),
                            |s| s.0.clone(),
                            move |s, _| {
                                let id = s.with_untracked(|s| s.0.clone());
                                let anchor = in_view(format!("route-skip-{id:?}").as_str());
                                anchor.on_focus_in(move || reveal(anchor));
                                inspector::link_text(
                                    move || s.with(|s| s.1.clone()),
                                    move || nav::inspect(nav::Selection::Visit(id.clone())),
                                )
                                .element_ref(&anchor)
                                .test_id("rp-skipped-route")
                            },
                        )
                    },
                ))
        },
    )
}
