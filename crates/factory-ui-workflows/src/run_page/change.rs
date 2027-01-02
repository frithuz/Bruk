//! A gate and the working copy are separate destinations. Keep the
//! reader on the version they opened until they ask to see later work.
use super::*;
use factory_types::DiffFileChange;
use factory_ui_common::review::Surface;
use factory_workflows::{
    changes::{Coverage, Snapshot},
    run_description::change::{Change, DescriptionBy, Item, Part},
};
use std::collections::BTreeSet;
mod notes;
mod parts;
mod seen;

#[derive(Clone, PartialEq, Eq, Default)]
struct Document {
    primary: Option<Change>,
    lanes: Vec<Change>,
    previews: Vec<(Option<String>, Vec<DiffFileChange>)>,
    worktree: String,
    live: std::collections::BTreeMap<Option<factory_workflows::NodePath>, Vec<DiffFileChange>>,
}

fn latest<'a>(r: &'a WorkflowRunViewData, original: &Snapshot) -> Option<&'a Snapshot> {
    let changes = &r.facts.changes;
    match &original.lane {
        Some(lane) => changes.lanes.get(lane),
        None => changes.latest.as_ref(),
    }
}

impl Document {
    fn read(page: Page, gate: Option<&str>) -> Self {
        page.run.with(|r| {
            page.description.with(|d| {
                let changes = &r.facts.changes;
                if let Some(id) = gate {
                    return Self {
                        primary: changes.gates.get(id).map(|s| d.change(r, s)),
                        ..Self::default()
                    };
                }
                let primary = changes.latest.as_ref().map(|s| d.change(r, s));
                let lanes = changes
                    .lanes
                    .values()
                    .filter(|s| !s.files.is_empty() || s.coverage != Coverage::Complete)
                    .map(|s| d.change(r, s))
                    .collect();
                let mut previews = vec![];
                // Only the older projection needs the legacy diff tab's
                // previews. Never attach one to an original review.
                if primary.is_none() && changes.lanes.is_empty() {
                    if !r.diffs.is_empty() {
                        previews.push((None, r.diffs.clone()));
                    }
                    for lane in &r.lane_diffs {
                        previews.push((
                            Some(format!("{} · {}", lane.block_name, lane.lane)),
                            lane.diffs.clone(),
                        ));
                    }
                }
                let mut live = std::collections::BTreeMap::new();
                if !r.execution_state.is_terminal() && previews.is_empty() {
                    live.insert(None, r.diffs.clone());
                    for lane in &r.lane_diffs {
                        live.insert(Some(lane.block.child(&lane.lane)), lane.diffs.clone());
                    }
                }
                Self {
                    primary,
                    lanes,
                    live,
                    previews,
                    worktree: r.worktree_name.clone(),
                }
            })
        })
    }

    fn body(&self, ctx: Context) -> View {
        let mut body = view().gap(px(16.)).min_w(px(0.));
        if !self.worktree.is_empty() {
            body = body.child(inspector::body(format!("Worktree · {}", self.worktree)));
        }
        if let Some(change) = &self.primary {
            body = body.child(parts::snapshot(
                ctx,
                change,
                self.live.get(&change.lane).map_or(&[], Vec::as_slice),
            ));
        } else if self.previews.is_empty() {
            body = body.child(inspector::body(if ctx.gate.get().is_some() {
                "Git changes weren’t recorded for this version. Start a new run for a fresh review."
            } else {
                "Git changes weren’t recorded for this version."
            }));
        }
        for change in &self.lanes {
            body = body.child(parts::snapshot(
                ctx,
                change,
                self.live.get(&change.lane).map_or(&[], Vec::as_slice),
            ));
        }
        if !self.previews.is_empty() {
            body = body.child(previews(&self.previews));
        }
        body
    }
}
fn previews(groups: &[(Option<String>, Vec<DiffFileChange>)]) -> View {
    let folded = signal(BTreeSet::new());
    let mut body = view()
        .gap(px(8.))
        .min_w(px(0.))
        .test_id("rp-legacy-changes")
        .child(inspector::body(
            "Saved previews · The complete diff and its authors weren’t recorded.",
        ));
    for (i, (lane, files)) in groups.iter().enumerate() {
        if let Some(name) = lane {
            body = body.child(inspector::label(format!("Lane · {name}")));
        }
        for file in files {
            body = body.child(factory_ui_common::diff::diff_file_card(
                file,
                false,
                folded,
                &format!("{i}/"),
            ));
        }
    }
    body
}

#[derive(Clone, Copy)]
struct Context {
    page: Page,
    run: Stored<String>,
    gate: Stored<Option<String>>,
    bookmarks: store::review::bookmarks::Bookmarks,
}
impl Context {
    fn new(page: Page, gate: Option<String>) -> Self {
        Self {
            page,
            run: stored(page.id.get_untracked()),
            gate: stored(gate),
            bookmarks: store::review::bookmarks::Bookmarks::open(
                nsh_core::element::untracked(store::selected_project_id).unwrap_or_default(),
                &page.id.get_untracked(),
            ),
        }
    }

    fn key(self, suffix: &str) -> String {
        self.gate.with(|g| format!("changes-{g:?}-{suffix}"))
    }
    fn expanded(self, key: &str) -> Signal<bool> {
        self.toggle(key, false)
    }
    fn toggle(self, key: &str, default: bool) -> Signal<bool> {
        let key = self.key(key);
        let value = signal(
            default
                ^ self
                    .run
                    .with(|id| nav::recall(id, |m| m.folds.contains(&key))),
        );
        effect(move || {
            let open = value.get();
            self.run.with(|id| {
                nav::remember(id, |m| {
                    if open != default {
                        m.folds.insert(key.clone());
                    } else {
                        m.folds.remove(&key);
                    }
                })
            });
        });
        value
    }
}
fn title(page: Page, gate: &str) -> String {
    page.run.with(|r| {
        page.description.with(|d| {
            let Some((row, s)) = r
                .steps
                .iter()
                .enumerate()
                .find(|(_, s)| s.gate_id.as_deref() == Some(gate))
            else {
                return "Original review · Details unavailable".to_owned();
            };
            let ordinal = d
                .at_row(row)
                .map(|v| format!(" · Try {}", v.ordinal))
                .unwrap_or_default();
            format!("Original review · {}{ordinal}", s.title)
        })
    })
}

pub(super) fn panel(page: Page, gate: Option<String>) -> impl IntoElement {
    nsh_core::element::on_key_with(
        "escape",
        nsh_core::element::KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            ..Default::default()
        },
        |_| nav::back(),
    );
    let ctx = Context::new(page, gate.clone());
    let read = move || {
        ctx.gate
            .with(|g| Arc::new(Document::read(page, g.as_deref())))
    };
    let change = computed(read);
    let pinned = signal(change.get_untracked());
    let shown = computed(move || {
        if ctx.gate.with(|g| g.is_some()) {
            change.get()
        } else {
            pinned.get()
        }
    });
    let mut body = view().min_w(px(0.)).gap(px(14.)).px(px(20.)).py(px(12.));
    if let Some(gate) = gate.as_ref() {
        let id = gate.clone();
        let header = computed(move || title(page, &id));
        let id = gate.clone();
        let changed = computed(move || {
            page.run.with(|r| {
                r.facts.changes.gates.get(&id).is_some_and(|original| {
                    latest(r, original)
                        .is_none_or(|s| s.key != original.key || s.coverage != original.coverage)
                })
            })
        });
        body = body.child(
            view()
                .gap(px(5.))
                .min_w(px(0.))
                .test_id("rp-reviewed-version")
                .child(dynamic(move || inspector::label(header.get())))
                .child(when(
                    move || changed.get(),
                    || inspector::body("The checkout changed after this review was requested."),
                ))
                .child(
                    inspector::link("Show latest changes", || nav::open(Screen::Changes(None)))
                        .element_ref(&focus("latest-changes"))
                        .test_id("rp-show-latest"),
                ),
        );
    } else {
        let newer = computed(move || shown.get() != change.get());
        body = body.child(dynamic(move || {
            if newer.get() {
                view()
                    .gap(px(4.))
                    .child(inspector::label("New changes are available"))
                    .child(
                        inspector::link("Show latest changes", move || {
                            pinned.set(change.get_untracked())
                        })
                        .test_id("rp-show-latest"),
                    )
            } else {
                view().child(inspector::label("Latest changes"))
            }
        }));
    }
    body = body.child(dynamic(move || shown.with(|doc| doc.body(ctx))));
    if let Some(id) = gate {
        body = body.child(
            view()
                .min_w(px(0.))
                .gap(px(10.))
                .p(px(14.))
                .rounded(px(10.))
                .bg(palette::subtle_surface_bg())
                .test_id("rp-change-decision")
                .child(
                    view()
                        .element_ref(&in_view("decision"))
                        .role(AccessibilityRole::Header)
                        .label("Your review")
                        .focusable(true)
                        .test_id("rp-decision-heading")
                        .focus_visible(factory_ui_common::controls::focus_ring)
                        .child(inspector::label("Your review")),
                )
                .child(review::decision(page, &id, Surface::Change)),
        );
    }
    ctx.run
        .with(|id| remembered_scroll(id, &ctx.key("main")))
        .test_id("rp-change-scroll")
        .child(body)
}

pub(super) fn side(page: Page, gate: Option<String>) -> impl IntoElement {
    let mut body = view().min_w(px(0.)).p(px(16.)).gap(px(14.));
    if let Some(id) = &gate {
        body = body
            .child(
                inspector::details_heading()
                    .label("Your review")
                    .child(inspector::label("Your review")),
            )
            .child(review::decision(page, id, Surface::Inspector));
    } else {
        body = body.child(
            inspector::details_heading()
                .label("Run changes")
                .child(inspector::label("Run changes")),
        );
        let original = computed(move || {
            page.run.with(|r| {
                r.steps
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        let gate = s.gate_id.as_ref()?;
                        (r.facts.changes.gates.contains_key(gate)
                            || s.status == factory_workflows::RunStepStatus::NeedsApproval)
                            .then(|| {
                                (
                                    gate.clone(),
                                    format!("Review · {} · Step {}", s.title, i + 1),
                                )
                            })
                    })
                    .collect::<Vec<_>>()
            })
        });
        body = body.child(each(
            move || original.get(),
            |(id, _): &(String, String)| id.clone(),
            move |link, _| {
                let (id, label) = link.get_untracked();
                inspector::link(label, move || nav::open(Screen::Changes(Some(id.clone()))))
            },
        ));
    }
    body = body
        .child(inspector::link("Show all activity", || {
            nav::open(Screen::Activity(Activity::All))
        }))
        .child(factory_ui_common::module_slots::module_inspector_panels());
    remembered_scroll(&page.id.get_untracked(), &format!("change-side-{gate:?}"))
        .test_id("wf-inspector-panel")
        .bg(palette::card_bg())
        .child(body)
}
