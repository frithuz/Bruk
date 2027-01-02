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
                            format!("{} · Try {} · {}", v.title, v.ordinal, v.label()),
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
