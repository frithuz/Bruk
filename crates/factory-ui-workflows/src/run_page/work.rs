//! Persistent run controls. The live job is never chosen from the
//! inspector, and a nonempty draft stays with its original recipient.
use super::*;
use factory_ui_common::controls::choice_select;
use factory_workflows::{RunStepStatus as Status, run_description::VisitId};
use nsh_base::SelectItem;
use std::collections::BTreeSet;

pub(super) fn heading(page: Page) -> impl IntoElement {
    let collapsed = signal(BTreeSet::new());
    scroll()
        .test_id("rp-summary-scroll")
        .max_h(relative(0.43))
        .min_w(px(0.))
        .child(
            view()
                .min_w(px(0.))
                .gap(px(6.))
                .child(view().px(px(20.)).child(banners::banners(collapsed)))
                .child(inspector::requests(page)),
        )
}

pub(super) fn questions() -> impl IntoElement {
    let has = computed(|| !store::workflow_run_question_rounds().is_empty());
    when(
        move || has.get(),
        || {
            scroll()
                .test_id("rp-questions")
                .max_h(relative(0.26))
                .min_w(px(0.))
                .child(controls::question_rounds_bar())
        },
    )
}

#[derive(Clone, PartialEq, Eq)]
struct Job {
    id: VisitId,
    row: usize,
    title: String,
    actor: String,
}
impl Job {
    fn key(&self) -> String {
        match &self.id {
            VisitId::Row(i) => format!("row-{i}"),
            VisitId::Attempt(id) => format!("attempt-{id}"),
        }
    }
}

fn jobs(page: Page) -> Vec<Job> {
    page.description.with(|d| {
        page.run.with(|r| {
            d.visits
                .iter()
                .filter(|v| {
                    v.status == Status::Running
                        && v.kind != "approval_gate"
                        && d.at_row(v.row).is_some_and(|latest| latest.id == v.id)
                })
                .map(|v| {
                    let actor = v
                        .record(r)
                        .map(|rec| rec.agent_name.as_str())
                        .or_else(|| {
                            r.steps
                                .get(v.row)
                                .map(|step| step.agent.agent_name.as_str())
                        })
                        .filter(|s| !s.is_empty())
                        .or(v.actor.as_deref())
                        .unwrap_or(&v.title)
                        .to_owned();
                    Job {
                        id: v.id.clone(),
                        row: v.row,
                        title: v.title.clone(),
                        actor,
                    }
                })
                .collect()
        })
    })
}

pub(super) fn steering(page: Page) -> impl IntoElement {
    let id = page.id.get_untracked();
    let (initial, pin) = nav::recall(&id, |m| {
        (
            m.drafts.get("steer").cloned().unwrap_or_default(),
            m.steering.clone(),
        )
    });
    let draft = signal(initial);
    let pinned = signal(pin);
    let running = computed(move || jobs(page));
    let active = computed(move || page.run.with(|r| r.active_step_index));
    let target = computed(move || {
        running.with(|jobs| {
            if let Some(id) = pinned.get() {
                jobs.iter().find(|j| j.id == id).cloned()
            } else if jobs.len() == 1 {
                jobs.first().cloned()
            } else {
                jobs.iter().find(|j| j.row == active.get()).cloned()
            }
        })
    });
    let stale = computed(move || pinned.with(Option::is_some) && target.with(Option::is_none));
    effect(move || {
        let text = draft.get();
        if text.is_empty() && stale.get() {
            pinned.set(None);
        } else if !text.is_empty()
            && pinned.with_untracked(Option::is_none)
            && let Some(job) = target.get_untracked()
        {
            pinned.set(Some(job.id));
        }
    });
    effect(move || {
        let text = draft.get();
        let pin = pinned.get();
        nav::remember(&id, |m| {
            if text.is_empty() {
                m.drafts.remove("steer");
            } else {
                m.drafts.insert("steer".into(), text);
            }
            m.steering = pin;
        });
    });
    let label = move || {
        target.with(|job| match job {
            Some(job) => format!("Tell {} something while it works", job.actor),
            None if stale.get() => {
                "That step is no longer running. Choose a running step to send this note.".into()
            }
            None if running.with(Vec::is_empty) => "Steer this step".into(),
            None => "Choose a step to steer".into(),
        })
    };
    let visible = computed(move || {
        page.run.with(|r| {
            !r.execution_state.is_held()
                && r.execution_state != RunExecutionState::Interrupted
                && !r.is_empty()
        })
    });
    when(
        move || visible.get(),
        move || {
            let picker = view()
                .gap(px(6.))
                .flex_row()
                .flex_wrap()
                .items_center()
                .child(when(
                    move || {
                        target.with(Option::is_some) || stale.get() || !running.with(Vec::is_empty)
                    },
                    move || {
                        view().test_id("rp-recipient").min_w(px(0.)).child(
                            text(label)
                                .shrink_and_wrap()
                                .text_size(px(12.))
                                .text_color(palette::text_secondary()),
                        )
                    },
                ))
                .child(dynamic(move || {
                    let jobs = running.get();
                    if jobs.is_empty() || (jobs.len() == 1 && !stale.get()) {
                        return None;
                    }
                    let choices = jobs
                        .iter()
                        .map(|j| SelectItem::new(j.key(), j.title.clone()))
                        .collect();
                    Some(
                        view().test_id("wf-run-steer-target").max_w(px(240.)).child(
                            choice_select(
                                "Running step to steer",
                                "Choose step",
                                choices,
                                move || target.with(|j| j.as_ref().map(|j| j.key().into())),
                            )
                            .test_id("wf-run-steer-select")
                            .placement(Placement::Top)
                            .on_change(
                                move |value: &Option<SharedString>| {
                                    if let Some(key) = value.as_deref()
                                        && let Some(job) = jobs.iter().find(|j| j.key() == key)
                                        && running.with_untracked(|jobs| {
                                            jobs.iter().any(|j| j.id == job.id)
                                        })
                                    {
                                        pinned.set(Some(job.id.clone()));
                                    }
                                },
                            ),
                        ),
                    )
                }));
            controls::composer(
                draft,
                picker,
                label,
                move || {
                    if let Some(job) = target.get_untracked()
                        && nav::steer(&page.id.get_untracked(), &job.id, &draft.get_untracked())
                    {
                        draft.set(String::new());
                    }
                },
                move || {
                    target.with(Option::is_none) || store::active_workflow_run_state().is_terminal()
                },
            )
        },
    )
}

pub(super) fn tabs(page: Page, width: Signal<f32>) -> impl IntoElement {
    let tabs = computed(|| {
        store::module_run_tabs()
            .into_iter()
            .filter(|tab| tab.available)
            .collect::<Vec<_>>()
    });
    let fits = computed(move || {
        tabs.with(|tabs| {
            let allowance = width.get() - 920.;
            tabs.iter()
                .map(|tab| tab.title.chars().count() as f32 * 8. + 32.)
                .sum::<f32>()
                <= allowance
        })
    });
    dynamic(move || {
        let tabs = tabs.get();
        if tabs.is_empty() {
            return None;
        }
        if !fits.get() {
            let choices = tabs
                .iter()
                .map(|tab| {
                    SelectItem::new(
                        tab.reference(),
                        format!("{} · {}", tab.title, tab.module_name),
                    )
                })
                .collect();
            return Some(
                choice_select("More run views", "More", choices, move || {
                    match page.screen.get() {
                        Screen::Module(name) => Some(name.into()),
                        _ => None,
                    }
                })
                .test_id("rp-more")
                .max_w(px(164.))
                .on_change(|value: &Option<SharedString>| {
                    if let Some(name) = value.as_deref()
                        && store::module_run_tab_available(name)
                    {
                        nav::open(Screen::Module(name.into()));
                    }
                })
                .into_element(),
            );
        }
        let mut row = nsh_base::tabs()
            .accessibility_label("Module run views")
            .orientation(nsh_core::geometry::Axis::Horizontal)
            .flex_row()
            .flex_wrap()
            .gap(px(6.));
        for tab in tabs {
            let name = tab.reference();
            let selected = name.clone();
            let id = factory_ui_common::module_chrome::chrome_test_id(
                "wf-tab-module",
                &tab.module_id,
                &tab.view_id,
            );
            let chosen = move || {
                page.screen
                    .with(|s| matches!(s,Screen::Module(m) if m==&selected))
            };
            row = row.child(
                detail_tab(format!("{} · {}", tab.title, tab.module_name))
                    .test_id(&id)
                    .element_ref(&focus(id.as_str()))
                    .selected(chosen)
                    .on_press(move || nav::open(Screen::Module(name.clone())))
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .hover(|s| s.bg(palette::sidebar_hover_bg()))
                    .child(inspector::label(tab.title)),
            );
        }
        Some(row.into_element())
    })
}

pub(super) fn module(page: Page, reference: String) -> impl IntoElement {
    nsh_core::element::on_key_with(
        "escape",
        nsh_core::element::KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            ..Default::default()
        },
        |_| nav::back(),
    );
    let selected =
        computed(move || store::module_run_tab_available(&reference).then(|| reference.clone()));
    effect(move || {
        if selected.with(Option::is_none) && page.screen.with(|s| matches!(s, Screen::Module(_))) {
            nav::back()
        }
    });
    // Modules read one workflow row at a time. Keep the selection
    // available while the tab is open, including queued rows.
    let rows = computed(move || {
        page.run.with(|r| {
            r.steps
                .iter()
                .enumerate()
                .map(|(i, step)| (i, format!("{}. {}", i + 1, step.title)))
                .collect::<Vec<_>>()
        })
    });
    remembered_scroll(&page.id.get_untracked(), "module")
        .test_id("rp-module")
        .child(dynamic(move || {
            let rows = rows.get();
            (rows.len() > 1).then(|| {
                view().px(px(22.)).py(px(8.)).min_w(px(0.)).child(
                    choice_select(
                        "Step for module view",
                        "Choose a step",
                        rows.iter()
                            .map(|(i, label)| SelectItem::new(i.to_string(), label.clone()))
                            .collect(),
                        || nav::selected_module_row().map(|i| i.to_string().into()),
                    )
                    .test_id("rp-module-step")
                    .on_change(move |val: &Option<SharedString>| {
                        if let Some(i) = val.as_deref().and_then(|s| s.parse::<usize>().ok()) {
                            store::select_workflow_run_step(i);
                        }
                    }),
                )
            })
        }))
        .child(controls::module_tab_content(selected))
}
