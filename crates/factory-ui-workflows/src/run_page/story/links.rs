//! Native links remain mounted as sentences change. The grouped label
//! reads the complete paragraph. Plain visual fragments are hidden from
//! accessibility, and every link has its own step name and status.
use super::*;
use factory_workflows::run_description::{
    StepKey,
    story::{Link, Target},
};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Default)]
struct Locations {
    focused: Option<(Band, Target, nav::Selection)>,
    links: HashMap<Target, ElementRef>,
    headings: HashMap<Band, ElementRef>,
}

#[derive(Clone, Default)]
pub(super) struct Reading(Rc<RefCell<Locations>>);

impl Reading {
    pub(super) fn track(page: Page, story: Memo<Story>) -> Self {
        let reading = Self::default();
        let state = reading.clone();
        effect(move || {
            let Some((band, mut key, selected)) = state.0.borrow().focused.clone() else {
                story.with(|_| ());
                return;
            };
            if let nav::Selection::Upcoming(step, index) = selected
                && let Some(started) = page
                    .description
                    .with(|d| Some(d.visits[*d.step(&step)?.visits.get(index)?].id.clone()))
            {
                key = Target::Try(started);
            }
            if story.with(|s| {
                band.paragraph(s)
                    .words
                    .iter()
                    .any(|w| w.link.as_ref().is_some_and(|l| l.target == key))
            }) {
                return;
            }
            // A running try can move into history. Resolve it after
            // keyed rows in all paragraphs have reconciled.
            let state = state.clone();
            after_answer(move || {
                let places = state.0.borrow();
                if let Some(to) = places
                    .links
                    .get(&key)
                    .or_else(|| places.headings.get(&band))
                    .or_else(|| places.headings.get(&Band::Current))
                {
                    to.focus();
                }
            });
        });
        reading
    }
    pub(super) fn heading(&self, band: Band) -> ElementRef {
        let anchor = element_ref();
        self.0.borrow_mut().headings.insert(band, anchor);
        let state = self.clone();
        cleanup(move || {
            state.0.borrow_mut().headings.remove(&band);
        });
        anchor
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Word(usize),
    Link(Target),
}
#[derive(Clone, PartialEq, Eq)]
struct Piece {
    key: Key,
    text: String,
    link: Option<Link>,
}

// Keep punctuation attached to the word it follows. Long phrases
// wrap inside their one native button, with one ring around all lines.
fn pieces(p: &Paragraph) -> Vec<Piece> {
    let mut result = Vec::<Piece>::new();
    for item in &p.words {
        if let Some(link) = &item.link {
            result.push(Piece {
                key: Key::Link(link.target.clone()),
                text: item.text.clone(),
                link: Some(link.clone()),
            });
        } else {
            let mut words = item.text.as_str();
            if let Some(last) = result.last_mut() {
                let rest = words.trim_start_matches(['.', ',', '!', '?', ')', '”']);
                last.text.push_str(&words[..words.len() - rest.len()]);
                words = rest;
            }
            for word in words.split_whitespace() {
                result.push(Piece {
                    key: Key::Word(result.len()),
                    text: word.to_owned(),
                    link: None,
                });
            }
        }
    }
    result
}

fn selection(page: Page, key: &Target) -> nav::Selection {
    match key {
        Target::Try(id) => nav::Selection::Visit(id.clone()),
        Target::Future(path) => {
            let step = StepKey::Path(path.clone());
            let index = page
                .description
                .with(|d| d.step(&step).map_or(0, |s| s.visits.len()));
            nav::Selection::Upcoming(step, index)
        }
    }
}

fn question(page: Page, target: &Target) -> Option<String> {
    let Target::Try(id) = target else { return None };
    page.description.with(|d| {
        page.run.with(|r| {
            let step = r.steps.get(d.visit(id)?.row)?;
            if step.status != factory_workflows::RunStepStatus::WaitingForAnswers {
                return None;
            }
            Some(step.question_round.as_ref()?.id.clone())
        })
    })
}

fn matches(page: Page, key: &Target) -> bool {
    page.selection.with(|selected| match (selected, key) {
        (Some(nav::Selection::Visit(id)), Target::Try(visit)) => id == visit,
        (Some(nav::Selection::Upcoming(step, n)), Target::Try(id)) => page.description.with(|d| {
            d.step(step)
                .and_then(|s| s.visits.get(*n))
                .is_some_and(|i| d.visits[*i].id == *id)
        }),
        (Some(nav::Selection::Upcoming(step, n)), Target::Future(path)) => {
            step == &StepKey::Path(path.clone())
                && page
                    .description
                    .with(|d| d.step(step).map_or(0, |s| s.visits.len()) == *n)
        }
        (Some(nav::Selection::Step(step)), Target::Try(id)) => page.description.with(|d| {
            d.step(step)
                .and_then(|s| s.visits.last())
                .is_some_and(|i| d.visits[*i].id == *id)
        }),
        (Some(nav::Selection::Step(step)), Target::Future(path)) => {
            step == &StepKey::Path(path.clone())
                && page.description.with(|d| d.step(step).is_none())
        }
        (Some(nav::Selection::Gate(gate)), Target::Try(id)) => page.description.with(|d| {
            d.visit(id).is_some_and(|v| {
                page.run.with(|r| {
                    r.steps
                        .get(v.row)
                        .is_some_and(|s| s.gate_id.as_ref() == Some(gate))
                })
            })
        }),
        _ => false,
    })
}

pub(super) fn paragraph(
    page: Page,
    band: Band,
    paragraph: Memo<Paragraph>,
    reading: Reading,
) -> impl IntoElement {
    let current = band == Band::Current;
    view()
        .role(AccessibilityRole::Group)
        .label(move || paragraph.with(Paragraph::text))
        .test_id(&format!("{}-paragraph", band.id()))
        .min_w(px(0.))
        .flex_shrink(1.)
        .flex_grow(1.)
        .basis(px(370.))
        .max_w(px(if current { 806. } else { 710. }))
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap_x(px(if current { 6. } else { 5. }))
        .gap_y(px(3.))
        .child(each(
            move || paragraph.with(pieces),
            |part: &Piece| part.key.clone(),
            move |entry, _| {
                let label = text(move || entry.with(|part| part.text.clone()))
                    .text_size(px(if current { 23. } else { 20. }))
                    .line_height(px(if current { 32. } else { 29. }))
                    .shrink_and_wrap()
                    .text_color(palette::text_primary());
                let Some(link) = entry.with_untracked(|p| p.link.clone()) else {
                    return view()
                        .accessibility_elements_hidden(true)
                        .max_w(relative(1.))
                        .child(label)
                        .into_element();
                };
                let target = link.target;
                let to = target.clone();
                let selected = computed(move || matches(page, &to));
                let anchor = in_view(format!("{}-{target:?}", band.id()).as_str());
                reading.0.borrow_mut().links.insert(target.clone(), anchor);
                let state = reading.clone();
                let key = target.clone();
                cleanup(move || {
                    let mut places = state.0.borrow_mut();
                    if places.links.get(&key) == Some(&anchor) {
                        places.links.remove(&key);
                    }
                });
                let state = reading.clone();
                let key = target.clone();
                anchor.on_focus_in(move || {
                    state.0.borrow_mut().focused = Some((band, key.clone(), selection(page, &key)));
                    anchor.reveal(
                        RevealOptions::default()
                            .vertical(ScrollAlignment::Nearest)
                            .animated(false),
                    );
                });
                let state = reading.clone();
                anchor.on_focus_out(move || {
                    state.0.borrow_mut().focused = None;
                });
                let id = format!("{}-step", band.id());
                button()
                    .element_ref(&anchor)
                    .test_id(&id)
                    .role(AccessibilityRole::Link)
                    .selected(move || selected.get())
                    .accessibility_label(move || {
                        entry.with(|part| {
                            part.link.as_ref().map(|link| {
                                SharedString::from(format!(
                                    "{}, {}, {}",
                                    link.title,
                                    link.status,
                                    if question(page, &link.target).is_some() {
                                        "go to questions"
                                    } else {
                                        "opens details"
                                    }
                                ))
                            })
                        })
                    })
                    .max_w(relative(1.))
                    .min_w(px(0.))
                    .rounded(px(4.))
                    .on_press(move || {
                        nav::inspect(selection(page, &target));
                        if let Some(id) = question(page, &target) {
                            nav::focus_answer(&id)
                        }
                    })
                    .style_when(
                        move || selected.get(),
                        |s| s.bg(palette::card_selected_bg()),
                    )
                    .hover(|s| s.bg(palette::sidebar_hover_bg()))
                    .child(
                        label
                            .test_id(&format!("{id}-words"))
                            .font_weight(FontWeight::MEDIUM)
                            .style_when(move || selected.get(), |s| s.font_weight(FontWeight::BOLD))
                            .underline()
                            .underline_offset(px(3.))
                            .text_decoration_color(palette::accent_text()),
                    )
                    .into_element()
            },
        ))
}
