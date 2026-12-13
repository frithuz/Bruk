//! Visual Workflow Editor page: breadcrumb header with unsaved badge & actions,
//! left step-types palette, centered visual flow canvas with loops, `on_failure:` handlers and
//! parallel blocks' `on_merge_conflict:` handlers, and contextual right-hand inspector matching
//! `13 WorkflowEditor.png`.

use factory_config::PreferencesTab;
use factory_types::{ExitField, ExitOperator, LoopRepeatMode, LoopWaitBetween, WorkKind};
use factory_ui_common::settings_form::{SettingsForm, SettingsFormState};
use factory_workflows::graph::{BlockKind, DiagramHandler, DiagramItem, HandlerThen};
use factory_workflows::{
    EditorBranchBlock, EditorLoopBlock, EditorParallelBlock, EditorSelection, EditorStep, JoinMode,
    LaneFailure, LoopExitCondition, ModuleStepType, PaletteCategory, SpineItem, StepList,
    StepTypeKind, WorkflowEditorDocument, WorkflowInputSpec, inputs_summary,
};
use nsh_base::{ButtonElement, SelectItem, SelectValue, button, input, select};
use nsh_core::prelude::*;

use factory_store as store;
use factory_ui_kit::{icons, long_text::TextInRow, palette};

use crate::canvas_drag::{CanvasDrag, CanvasList};
use crate::held_back::{held_back_banner, notice_banner};
use crate::run_form::run_form_card;

const PALETTE_WIDTH: f32 = 252.0;
const INSPECTOR_WIDTH: f32 = 316.0;
const CANVAS_FLOW_WIDTH: f32 = 564.0;
/// How far a step's or block's `on_failure:` card (or a parallel block's `on_merge_conflict:`
/// card) sits in from the left of the spine.
const HANDLER_INDENT: f32 = 36.0;
/// The most the header's project name takes, cut with an ellipsis past it, so a long one leaves
/// the workflow's name room (BRUK-236).
const PROJECT_NAME_MAX_WIDTH: f32 = 240.0;

// --- Top Header Bar (Full-Width Editor Mode) --------------------------------------------

/// Top header bar shown when `ActiveView::WorkflowEditor` is active.
pub fn workflow_editor_header() -> impl IntoElement {
    view()
        .test_id("wfe-header")
        .h(px(54.0))
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .pl(move || {
            let inset = nsh_core::element::desktop::title_bar().left.0;
            if inset > 0.0 {
                px(inset + 10.0)
            } else {
                px(14.0)
            }
        })
        .pr(px(18.0))
        .bg(palette::header_bg())
        .border_b_1()
        .border_color(palette::border_color())
        .window_drag(true)
        .child(header_breadcrumb_cluster())
        .child(header_actions_cluster())
}

/// The header's back button, where the workflow is (its project's name and its own), its origin
/// and whether it has unsaved changes. In a window too narrow for all of it beside the actions,
/// the workflow's name gives up room and ends with an ellipsis, so the badges and the actions,
/// Run… among them, stay whole and in the window; the project's name keeps its width up to
/// [`PROJECT_NAME_MAX_WIDTH`] (BRUK-236).
fn header_breadcrumb_cluster() -> impl IntoElement {
    view()
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .window_drag(false)
        .child(
            button()
                .test_id("wfe-header-back")
                .accessibility_label("Back to Workflows")
                .on_press(store::close_workflow_editor)
                .w(px(26.0))
                .h(px(26.0))
                .rounded(px(6.0))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::sidebar_hover_bg()))
                .active(|s| s.opacity(0.75))
                .child(icons::chevron_left(palette::text_secondary())),
        )
        .child(
            view()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    button()
                        .test_id("wfe-breadcrumb-project")
                        .accessibility_label("Project Workflows")
                        .on_press(store::open_workflows_from_editor)
                        .max_w(px(PROJECT_NAME_MAX_WIDTH))
                        .rounded(px(4.5))
                        .px(px(3.0))
                        .py(px(2.0))
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .child(
                            text(move || store::active_workflow_editor().project_name)
                                .shrink_and_truncate()
                                .text_size(px(13.0))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    text("›")
                        .text_size(px(13.0))
                        .text_color(palette::text_muted()),
                )
                .child(
                    button()
                        .test_id("wfe-breadcrumb-workflows")
                        .accessibility_label("Workflows")
                        .on_press(store::open_workflows_from_editor)
                        .rounded(px(4.5))
                        .px(px(3.0))
                        .py(px(2.0))
                        .hover(|s| s.bg(palette::sidebar_hover_bg()))
                        .child(
                            text("Workflows")
                                .text_size(px(13.0))
                                .text_color(palette::text_muted()),
                        ),
                )
                .child(
                    text("›")
                        .text_size(px(13.0))
                        .text_color(palette::text_muted()),
                )
                .child(
                    text(move || store::active_workflow_editor().workflow_name)
                        .test_id("wfe-breadcrumb-workflow")
                        .shrink_and_truncate()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(when(
            || store::active_workflow_editor().origin.is_some(),
            || {
                let badge = store::active_workflow_editor()
                    .origin
                    .map(|o| o.badge_label())
                    .unwrap_or_default();
                view()
                    .test_id("wfe-origin-badge")
                    .ml(px(4.0))
                    .px(px(7.5))
                    .py(px(2.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::card_inset_bg())
                    .child(
                        text(badge)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_secondary()),
                    )
            },
        ))
        .child(when(
            || store::active_workflow_editor().has_unsaved_changes,
            || {
                view()
                    .test_id("wfe-unsaved-badge")
                    .ml(px(4.0))
                    .px(px(8.0))
                    .py(px(2.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(palette::editor_unsaved_border())
                    .bg(palette::editor_unsaved_bg())
                    .child(
                        text("Unsaved changes")
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::editor_unsaved_text()),
                    )
            },
        ))
}

fn header_actions_cluster() -> impl IntoElement {
    view()
        .flex_shrink_0()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .window_drag(false)
        .child(
            button()
                .test_id("wfe-header-validate")
                .accessibility_label("Validate")
                .on_press(store::validate_workflow_editor)
                .h(px(30.0))
                .px(px(11.0))
                .rounded(px(7.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(icons::check(palette::text_secondary()))
                .child(
                    text("Validate")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .test_id("wfe-header-history")
                .accessibility_label("Version History")
                .on_press(store::toggle_workflow_editor_history)
                .w(px(30.0))
                .h(px(30.0))
                .rounded(px(7.5))
                .border_1()
                .border_color(move || {
                    if store::workflow_editor_history_open() {
                        palette::card_selected_border()
                    } else {
                        palette::border_color()
                    }
                })
                .bg(move || {
                    if store::workflow_editor_history_open() {
                        palette::card_selected_bg()
                    } else {
                        palette::control_bg()
                    }
                })
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(icons::clock_progress(14.0, palette::text_secondary())),
        )
        .child(
            button()
                .test_id("wfe-header-save")
                .accessibility_label("Save")
                .on_press(store::save_workflow_editor)
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(7.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .active(|s| s.opacity(0.8))
                .child(
                    text("Save")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_primary()),
                ),
        )
        .child(
            button()
                .test_id("wfe-header-run")
                .accessibility_label("Run…")
                // A workflow switched off, or held back from new runs (BRUK-106), runs once it
                // can; the canvas says why.
                .disabled(|| {
                    store::active_workflow_editor_hold().is_some()
                        || store::workflow_switched_off(&store::active_workflow_editor_workflow_id())
                })
                .disabled_style(|s| s.opacity(0.45))
                .on_press(|| {
                    if store::workflow_editor_run_open() {
                        store::close_workflow_editor_run_form();
                    } else {
                        store::open_workflow_editor_run_form();
                    }
                })
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(7.5))
                .bg(palette::nav_active_bg())
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .active(|s| s.opacity(0.85))
                .child(icons::play_filled(palette::nav_active_fg()))
                .child(
                    text("Run…")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::nav_active_fg()),
                ),
        )
        .child(factory_ui_common::module_chrome::module_toolbar_items())
}

// --- Main Three-Pane Layout -------------------------------------------------------------

/// Main visual workflow editor surface: step palette, visual flow canvas, and right inspector.
pub fn workflow_editor_view() -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .min_w(px(0.0))
        .flex_row()
        .bg(palette::canvas_bg())
        .child(left_step_palette())
        .child(center_workflow_canvas())
        .child(when(
            store::workflow_editor_inspector_visible,
            right_inspector_pane,
        ))
}

// --- Left Pane: Step Types Palette ------------------------------------------------------

fn left_step_palette() -> impl IntoElement {
    view()
        .w(px(PALETTE_WIDTH))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_r_1()
        .border_color(palette::border_color())
        .child(
            view().px(px(12.0)).pt(px(12.0)).pb(px(10.0)).child(
                view()
                    .h(px(30.0))
                    .px(px(9.0))
                    .rounded(px(7.5))
                    .border_1()
                    .border_color(palette::border_color())
                    .bg(palette::control_bg())
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(icons::search(palette::text_muted()))
                    .child(
                        input()
                            .test_id("wfe-palette-search")
                            .value(store::workflow_editor_palette_search)
                            .on_change(|next: &str| {
                                store::set_workflow_editor_palette_search(next);
                            })
                            .placeholder("Filter step types")
                            .flex_1()
                            .min_w(px(0.0))
                            .bg(AdaptiveColor::TRANSPARENT)
                            .text_size(px(12.0))
                            .text_color(palette::text_primary()),
                    ),
            ),
        )
        .child(scroll().flex_1().child(dynamic(|| {
            let query = store::workflow_editor_palette_search();
            let doc = store::active_workflow_editor();
            let highlighted = doc.highlighted_palette_kind();
            let highlighted_module_step = doc.highlighted_module_step();

            let mut list = view().px(px(12.0)).pb(px(18.0)).gap(px(14.0));
            let mut matched_any = false;

            let q = query.trim().to_ascii_lowercase();
            for category in PaletteCategory::ALL {
                // The project's composites, Bruk's and those modules add, from the catalog.
                if *category == PaletteCategory::Composites {
                    let catalog_composites: Vec<_> = store::active_catalog_composites()
                        .into_iter()
                        .filter(|c| {
                            q.is_empty()
                                || c.name.to_ascii_lowercase().contains(&q)
                                || c.id.to_ascii_lowercase().contains(&q)
                                || c.description.to_ascii_lowercase().contains(&q)
                                || "composites".contains(&q)
                        })
                        .collect();
                    if catalog_composites.is_empty() {
                        continue;
                    }
                    matched_any = true;
                    let mut section = view().gap(px(6.0)).child(
                        text(category.label())
                            .px(px(2.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    );
                    for comp in catalog_composites {
                        section = section.child(catalog_composite_palette_card(
                            comp.id,
                            comp.name,
                            format!("{} · {}", comp.origin.badge_label(), comp.description),
                        ));
                    }
                    list = list.child(section);
                    continue;
                }
                // The step types modules that are on contribute, with the module's badge.
                if *category == PaletteCategory::FromModules {
                    let module_steps: Vec<ModuleStepType> = store::module_step_types()
                        .into_iter()
                        .filter(|step_type| step_type.matches_query(&query))
                        .collect();
                    if module_steps.is_empty() {
                        continue;
                    }
                    matched_any = true;
                    let mut section = view().gap(px(6.0)).child(
                        text(category.label())
                            .px(px(2.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::text_muted()),
                    );
                    for step_type in module_steps {
                        let is_highlighted =
                            highlighted_module_step.as_deref() == Some(step_type.uses.as_str());
                        section =
                            section.child(module_step_palette_card(step_type, is_highlighted));
                    }
                    list = list.child(section);
                    continue;
                }

                let items: Vec<StepTypeKind> = StepTypeKind::ALL
                    .iter()
                    .copied()
                    .filter(|kind| kind.category() == *category && kind.matches_query(&query))
                    .collect();
                // Agents modules add join Bruk's own, with the module's badge.
                let module_agents: Vec<_> = if *category == PaletteCategory::Agents {
                    store::active_catalog_agents()
                        .into_iter()
                        .filter(|agent| agent.origin.is_installed_module())
                        .filter(|agent| {
                            q.is_empty()
                                || agent.name.to_ascii_lowercase().contains(&q)
                                || agent.id.to_ascii_lowercase().contains(&q)
                                || agent.description.to_ascii_lowercase().contains(&q)
                                || "agents".contains(&q)
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                if items.is_empty() && module_agents.is_empty() {
                    continue;
                }
                matched_any = true;

                let mut section = view().gap(px(6.0)).child(
                    text(category.label())
                        .px(px(2.0))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                );

                for kind in items {
                    let is_highlighted = highlighted == Some(kind);
                    section = section.child(palette_step_card(kind, is_highlighted));
                }
                for agent in module_agents {
                    let subtitle = if agent.description.is_empty() {
                        agent.origin.badge_label()
                    } else {
                        format!("{} · {}", agent.origin.badge_label(), agent.description)
                    };
                    section =
                        section.child(catalog_agent_palette_card(agent.id, agent.name, subtitle));
                }
                list = list.child(section);
            }

            if !matched_any {
                list = list.child(
                    view().py(px(20.0)).px(px(8.0)).items_center().child(
                        text("No matching step types")
                            .text_size(px(12.0))
                            .text_color(palette::text_muted()),
                    ),
                );
            }

            list
        })))
}

fn catalog_composite_palette_card(id: String, title: String, subtitle: String) -> impl IntoElement {
    let test_id = format!("wfe-palette-catalog-comp-{id}");
    let id_for_press = id.clone();
    catalog_palette_card(
        button()
            .test_id(&test_id)
            .accessibility_label(format!("Add composite {title}"))
            .on_press(move || store::add_workflow_editor_catalog_composite(&id_for_press)),
        icons::composite_grid(palette::text_muted()),
        title,
        subtitle,
    )
}

/// An agent a module adds, in the palette's Agents section.
fn catalog_agent_palette_card(id: String, title: String, subtitle: String) -> impl IntoElement {
    let test_id = format!("wfe-palette-catalog-agent-{id}");
    let id_for_press = id.clone();
    catalog_palette_card(
        button()
            .test_id(&test_id)
            .accessibility_label(format!("Add agent {title}"))
            .on_press(move || store::add_workflow_editor_catalog_agent(&id_for_press)),
        text(monogram(&title))
            .text_size(px(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_muted()),
        title,
        subtitle,
    )
}

/// The first letters of a name's first two words (`"Security reviewer"` → `"SR"`).
fn monogram(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// A palette card for something from the catalog: `badge` in its square, then its title and
/// subtitle.
fn catalog_palette_card(
    button: ButtonElement,
    badge: impl IntoElement,
    title: String,
    subtitle: String,
) -> impl IntoElement {
    button
        .rounded(px(8.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .px(px(9.0))
                .py(px(8.0))
                .child(
                    view()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(6.5))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .bg(palette::editor_palette_badge_bg())
                        .child(badge),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            text(title)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(subtitle)
                                .text_size(px(10.5))
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
}

/// A step type a module contributes (`step.type`), in the palette's From modules section, with
/// the module's badge.
fn module_step_palette_card(step_type: ModuleStepType, is_highlighted: bool) -> impl IntoElement {
    let uses = step_type.uses.clone();
    let title = step_type.descriptor.title.clone();
    let monogram = step_type.descriptor.monogram.trim().to_owned();
    button()
        .test_id(&step_type.palette_test_id())
        .accessibility_label(format!("Add {title} step"))
        .on_press(move || store::add_workflow_editor_module_step(&uses))
        .rounded(px(8.5))
        .border_1()
        .border_color(if is_highlighted {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if is_highlighted {
            palette::editor_loop_bg()
        } else {
            palette::card_bg()
        })
        .hover(move |s| {
            if is_highlighted {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .px(px(9.0))
                .py(px(8.0))
                .child(
                    view()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded(px(6.5))
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .bg(if is_highlighted {
                            palette::editor_loop_pill_bg()
                        } else {
                            palette::editor_palette_badge_bg()
                        })
                        .child(
                            text(monogram)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_highlighted {
                                    palette::link_blue()
                                } else {
                                    palette::text_secondary()
                                }),
                        ),
                )
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            text(title)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(step_type.palette_subtitle())
                                .text_size(px(10.5))
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
}

fn palette_step_card(kind: StepTypeKind, is_highlighted: bool) -> impl IntoElement {
    let badge: AnyElement = if kind == StepTypeKind::Loop {
        view()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(6.5))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(if is_highlighted {
                palette::editor_loop_pill_bg()
            } else {
                palette::editor_palette_badge_bg()
            })
            .child(icons::loop_arrows(if is_highlighted {
                palette::link_blue()
            } else {
                palette::text_secondary()
            }))
            .into_element()
    } else if kind.is_composite() {
        view()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(6.5))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(palette::editor_palette_badge_bg())
            .child(icons::composite_grid(palette::text_muted()))
            .into_element()
    } else {
        let monogram = kind.badge_monogram().unwrap_or("St");
        view()
            .w(px(26.0))
            .h(px(26.0))
            .rounded(px(6.5))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .bg(if is_highlighted {
                palette::editor_loop_pill_bg()
            } else {
                palette::editor_palette_badge_bg()
            })
            .child(
                text(monogram)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if is_highlighted {
                        palette::link_blue()
                    } else {
                        palette::text_secondary()
                    }),
            )
            .into_element()
    };

    button()
        .test_id(kind.test_id())
        .accessibility_label(format!("Add {} step", kind.title()))
        .on_press(move || store::add_workflow_editor_step(kind))
        .rounded(px(8.5))
        .border_1()
        .border_color(if is_highlighted {
            palette::card_selected_border()
        } else {
            palette::border_color()
        })
        .bg(if is_highlighted {
            palette::editor_loop_bg()
        } else {
            palette::card_bg()
        })
        .hover(move |s| {
            if is_highlighted {
                s
            } else {
                s.bg(palette::subtle_surface_bg())
            }
        })
        .active(|s| s.opacity(0.85))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .px(px(9.0))
                .py(px(8.0))
                .child(badge)
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(1.5))
                        .child(
                            text(kind.title())
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(kind.subtitle())
                                .text_size(px(10.5))
                                .text_color(palette::text_muted()),
                        ),
                ),
        )
}

// --- Center Pane: Visual Workflow Canvas ------------------------------------------------

fn center_workflow_canvas() -> impl IntoElement {
    let drag = CanvasDrag::new();
    drag.bind_escape();
    scroll()
        .element_ref(&drag.scroll)
        .on_scroll(move |e: &ScrollEvent| drag.scrolled(e))
        .flex_1()
        .min_w(px(0.0))
        .bg(palette::canvas_bg())
        .child(
            view()
                .element_ref(&drag.content)
                .child(dynamic(move || {
                    drag.clear_lists();
                    let doc = store::active_workflow_editor();
                    let validation = store::workflow_editor_validation();
                    let history_open = store::workflow_editor_history_open();
                    let run_open = store::workflow_editor_run_open();
                    let workflow_id = store::active_workflow_editor_workflow_id();
                    let off = store::workflow_switched_off_message(&workflow_id);

                    let mut inner = view().w(px(CANVAS_FLOW_WIDTH)).gap(px(0.0));

                    if let Some(report) = validation {
                        inner = inner.child(view().mb(px(14.0)).child(validation_banner(
                            report.is_valid,
                            &report.summary,
                            &report.issues,
                            &report.warnings,
                        )));
                    }

                    if history_open {
                        inner = inner.child(view().mb(px(14.0)).child(version_history_card(&doc)));
                    }

                    let blocked = off.is_some();
                    if let Some(message) = off {
                        inner = inner.child(view().mb(px(14.0)).child(notice_banner(
                            "wfe-off-banner",
                            "Off",
                            message,
                        )));
                    }
                    let hold = store::active_workflow_editor_hold();
                    if let Some(hold) = &hold {
                        inner = inner.child(
                            view()
                                .mb(px(14.0))
                                .child(held_back_banner("wfe", hold, None)),
                        );
                    }
                    // Runs that take a branch's case are held at a step of it that can't run now
                    // (BRUK-173); the workflow isn't held back for it.
                    let branch_holds = store::active_workflow_editor_branch_holds();
                    if !branch_holds.is_empty() {
                        inner = inner.child(view().mb(px(14.0)).child(notice_banner(
                            "wfe-branch-held-banner",
                            "Held if taken",
                            store::BranchHold::messages(&branch_holds),
                        )));
                    }

                    if run_open {
                        inner = inner.child(view().mb(px(14.0)).child(run_form_card(
                            "wfe",
                            &workflow_id,
                            &doc.workflow_name,
                            blocked || hold.is_some(),
                            store::close_workflow_editor_run_form,
                        )));
                    }

                    inner = inner.child(inputs_header_card(&doc));
                    inner = inner.child(canvas_nodes_spine(&doc, drag));

                    view()
                        .flex_1()
                        .items_center()
                        .px(px(28.0))
                        .py(px(22.0))
                        .child(inner)
                }))
                .child(drag.drop_line()),
        )
}

/// The result of Validate: green for a valid workflow, amber for a valid one with warnings (what
/// runs, but not quite as written), red for one with issues, listing its issues, then its warnings.
fn validation_banner(
    is_valid: bool,
    summary: &str,
    issues: &[String],
    warnings: &[String],
) -> impl IntoElement {
    let warned = is_valid && !warnings.is_empty();
    let tone = if !is_valid {
        palette::destructive_text()
    } else if warned {
        palette::warning_text()
    } else {
        palette::success_text()
    };
    let mut card = view()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(tone)
        .bg(if !is_valid {
            palette::status_error_bg()
        } else if warned {
            palette::status_warning_bg()
        } else {
            palette::status_success_bg()
        })
        .gap(px(4.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    view()
                        .flex_1()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .child(if !is_valid {
                            icons::alert_circle(palette::destructive_text()).into_element()
                        } else if warned {
                            icons::alert_circle(palette::warning_icon()).into_element()
                        } else {
                            icons::check(palette::success_text()).into_element()
                        })
                        .child(
                            text(summary.to_owned())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(tone),
                        ),
                )
                .child(
                    button()
                        .test_id("wfe-validation-dismiss")
                        .accessibility_label("Dismiss validation result")
                        .on_press(store::dismiss_workflow_editor_validation)
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(4.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        );

    for issue in issues {
        card = card.child(
            text(format!("• {issue}"))
                .pl(px(20.0))
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
        );
    }
    for warning in warnings {
        card = card.child(
            text(format!("• Warning: {warning}"))
                .pl(px(20.0))
                .text_size(px(11.5))
                .text_color(palette::warning_text()),
        );
    }

    card
}

fn version_history_card(doc: &WorkflowEditorDocument) -> impl IntoElement {
    let mut card = view()
        .p(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .gap(px(8.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    text("Version history")
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .accessibility_label("Close version history")
                        .on_press(store::toggle_workflow_editor_history)
                        .w(px(20.0))
                        .h(px(20.0))
                        .rounded(px(4.0))
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette::subtle_surface_bg()))
                        .child(icons::close_x(palette::text_muted())),
                ),
        );

    // A label too long for the room beside its version and its origin, such as the path of the
    // file the workflow was loaded from, wraps onto more lines there; the version and the origin
    // stay whole (BRUK-236).
    for rev in &doc.revisions {
        card = card.child(
            view()
                .test_id(&format!("wfe-revision-{}", rev.version))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.5))
                .bg(palette::card_inset_bg())
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(format!("v{}", rev.version))
                                .flex_shrink_0()
                                .app_class("font-mono")
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::link_blue()),
                        )
                        .child(
                            text(rev.label.clone())
                                .shrink_and_wrap()
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(rev.timestamp.clone())
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
        );
    }

    card
}

/// The workflow's inputs, at the top of the canvas: what a run of it is given, by Run… or by
/// intake for an issue. Selecting it shows them in the inspector.
fn inputs_header_card(doc: &WorkflowEditorDocument) -> impl IntoElement {
    let selected = doc.selected == EditorSelection::Inputs;

    let card = button()
        .test_id("wfe-node-inputs")
        .accessibility_label("Workflow inputs")
        .on_press(|| store::select_workflow_editor_node(EditorSelection::Inputs))
        .w_full()
        .rounded(px(12.0))
        .bg(palette::card_inset_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.9));

    let card = if selected {
        card.border_2()
            .border_color(palette::card_selected_border())
    } else {
        card.border_1().border_color(palette::border_color())
    };

    card.child(
        view()
            .w_full()
            .px(px(14.0))
            .py(px(12.0))
            .gap(px(8.0))
            .child(
                text("Inputs")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_muted()),
            )
            .child(
                text(inputs_summary(&doc.inputs))
                    .app_class("font-mono")
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary()),
            ),
    )
}

/// The workflow's steps top to bottom, laid out from its diagram as the run view draws a run's
/// (BRUK-168): each loop with its steps inside, each branch with its cases side by side
/// (BRUK-173), each parallel block with its `on_merge_conflict:` handler under it (BRUK-177), and
/// each step or block with its `on_failure:` handler under it (BRUK-170). Each step and block
/// can be dragged to another place, its handlers with it (BRUK-217).
fn canvas_nodes_spine(doc: &WorkflowEditorDocument, drag: CanvasDrag) -> impl IntoElement {
    let area = element_ref();
    let mut list = CanvasList::new(StepList::Spine, area, doc.nodes.len(), 18.0);
    let mut spine = view().element_ref(&area).w_full().gap(px(0.0));
    for item in &doc.spine() {
        let (id, card) = match item {
            SpineItem::Step { step, on_failure } => {
                let number = doc.step_number(&step.id).unwrap_or(1);
                let is_selected = doc.selected == EditorSelection::Step(step.id.clone());
                let mut card = view().w_full().child(step_card(step, number, is_selected));
                if let Some(handler) = on_failure {
                    card = card.child(on_failure_card(&step.id, handler));
                }
                (&step.id, card)
            }
            SpineItem::Loop {
                block,
                steps,
                on_failure,
            } => {
                let is_loop_selected = doc.selected == EditorSelection::Loop(block.id.clone());
                let mut card = view().w_full().child(loop_container_card(
                    doc,
                    drag,
                    block,
                    steps,
                    is_loop_selected,
                ));
                if let Some(handler) = on_failure {
                    card = card.child(on_failure_card(&block.id, handler));
                }
                (&block.id, card)
            }
            SpineItem::Branch {
                block,
                cases,
                on_failure,
            } => {
                let is_selected = doc.selected == EditorSelection::Branch(block.id.clone());
                let mut card = view().w_full().child(branch_container_card(
                    doc,
                    drag,
                    block,
                    cases,
                    is_selected,
                ));
                if let Some(handler) = on_failure {
                    card = card.child(on_failure_card(&block.id, handler));
                }
                (&block.id, card)
            }
            SpineItem::Parallel {
                block,
                lanes,
                pick,
                on_merge_conflict,
                on_failure,
            } => {
                let is_selected = doc.selected == EditorSelection::Parallel(block.id.clone());
                let mut card = view().w_full().child(parallel_container_card(
                    doc,
                    drag,
                    block,
                    lanes,
                    is_selected,
                ));
                if !pick.is_empty() {
                    card = card.child(pick_card(block, pick));
                }
                if !on_merge_conflict.is_empty() {
                    card = card.child(on_merge_conflict_card(block, on_merge_conflict));
                }
                if let Some(handler) = on_failure {
                    card = card.child(on_failure_card(&block.id, handler));
                }
                (&block.id, card)
            }
        };
        let card_ref = element_ref();
        if let Some((StepList::Spine, index)) = doc.locate(id) {
            list.card(index, card_ref);
        }
        spine = spine
            .child(vertical_connector(18.0))
            .child(drag.draggable(id, card.element_ref(&card_ref)));
    }

    let end = element_ref();
    list.end(end);
    drag.add_list(list);
    spine.child(
        view()
            .w_full()
            .items_center()
            .pt(px(16.0))
            .child(view().element_ref(&end).child(add_step_canvas_button())),
    )
}

/// The card of `step`, a step inside a block, with its `on_failure:` card `gap` under it, to
/// drag within its block's `list`, where it is at `index`, or out of it (BRUK-217).
fn inner_step_card(
    doc: &WorkflowEditorDocument,
    drag: CanvasDrag,
    list: &mut CanvasList,
    index: Option<usize>,
    step: &EditorStep,
    on_failure: Option<&DiagramHandler>,
    gap: f32,
) -> View {
    let number = doc.step_number(&step.id).unwrap_or(1);
    let selected = doc.selected == EditorSelection::Step(step.id.clone());
    let card_ref = element_ref();
    let mut card = view()
        .element_ref(&card_ref)
        .w_full()
        .gap(px(gap))
        .child(step_card(step, number, selected));
    if let Some(handler) = on_failure {
        card = card.child(on_failure_card(&step.id, handler));
    }
    if let Some(index) = index {
        list.card(index, card_ref);
    }
    drag.draggable(&step.id, card)
}

/// The `on_failure:` handler of the step or loop `owner`, under it (BRUK-170): the steps that run
/// once it fails (for a loop, once it runs out of attempts), and how the run goes on after them.
/// The editor shows it as the workflow file has it; it is edited there.
fn on_failure_card(owner: &str, handler: &DiagramHandler) -> impl IntoElement {
    let then = match (handler.then, handler.steps.is_empty()) {
        (HandlerThen::Fail, true) => "The failure goes on.",
        (HandlerThen::Fail, false) => "Then the failure goes on.",
        (HandlerThen::Continue, true) => "The run goes on.",
        (HandlerThen::Continue, false) => "Then the run goes on.",
    };
    handler_card(
        &format!("wfe-on-failure-{owner}"),
        "On failure",
        &handler.steps,
        then,
    )
}

/// The `pick:` steps of the parallel block `block`, under it (BRUK-178): the steps that choose the
/// lane it keeps once its lanes are done, and how the run goes on after them. Under another `join`
/// than `pick` the card says they never run. The editor shows them as the workflow file has them;
/// they are edited there.
fn pick_card(block: &EditorParallelBlock, steps: &[DiagramItem]) -> impl IntoElement {
    let then = match block.join {
        JoinMode::Pick => "Then only the lane they named keeps its changes, and the run goes on.",
        JoinMode::All | JoinMode::First => "They never run: only `join: pick` runs them.",
    };
    handler_card(&format!("wfe-pick-{}", block.id), "Pick", steps, then)
}

/// The `on_merge_conflict:` handler of the parallel block `block`, under it (BRUK-177): the steps
/// that run once its lanes' changes conflict as it joins them, and how the run goes on after them.
/// Under `join: first` and `join: pick` nothing conflicts, and the card says they never run. The
/// editor shows it as the workflow file has it; it is edited there.
fn on_merge_conflict_card(block: &EditorParallelBlock, steps: &[DiagramItem]) -> impl IntoElement {
    let then = match block.join {
        JoinMode::All => {
            "Then the run goes on once no conflict is left, and waits for you while one is."
        }
        JoinMode::First => "They never run: only the first lane's changes come in.",
        JoinMode::Pick => "They never run: only the picked lane's changes come in.",
    };
    handler_card(
        &format!("wfe-on-merge-conflict-{}", block.id),
        "On merge conflict",
        steps,
        then,
    )
}

/// A handler's card under what it handles: `title` over its steps, each with who runs it, and
/// `then`, how the run goes on after them.
fn handler_card(
    test_id: &str,
    title: &str,
    steps: &[DiagramItem],
    then: &str,
) -> impl IntoElement + use<> {
    let mut steps_col = view().w_full().gap(px(4.0));
    for item in steps {
        let (title, badge) = match item {
            DiagramItem::Step(step) => (step.title.clone(), step.actor_badge.clone()),
            DiagramItem::Block(block) => (
                block.title.clone(),
                match block.kind {
                    BlockKind::Loop { .. } => "Loop".to_owned(),
                    BlockKind::Composite { .. } => "Composite".to_owned(),
                    BlockKind::Branch { .. } => "Branch".to_owned(),
                    BlockKind::Parallel { .. } => "Parallel".to_owned(),
                },
            ),
        };
        // A badge that doesn't fit beside the step's title, such as a long shell command or agent
        // id, goes on to the next line, where it's cut with an ellipsis if it's still too long
        // (BRUK-236).
        steps_col = steps_col.child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(8.0))
                .gap_y(px(4.0))
                .child(
                    text(title)
                        .flex_grow(1.0)
                        .shrink_and_wrap()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_primary()),
                )
                .child(
                    view()
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.5))
                        .border_1()
                        .border_color(palette::editor_fallback_border())
                        .child(
                            text(badge)
                                .shrink_and_truncate()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                ),
        );
    }

    view()
        .w_full()
        .pl(px(HANDLER_INDENT))
        .child(amber_connector(10.0))
        .child(
            view()
                .test_id(test_id)
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(6.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(palette::editor_fallback_border())
                .bg(palette::editor_fallback_bg())
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icons::alert_circle(palette::editor_unsaved_text()))
                        .child(
                            text(title.to_owned())
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::editor_unsaved_text()),
                        ),
                )
                .child(steps_col)
                .child(
                    text(then.to_owned())
                        .text_size(px(11.0))
                        .text_color(palette::text_muted()),
                ),
        )
}

fn vertical_connector(height: f32) -> impl IntoElement {
    view().w_full().items_center().child(
        view()
            .w(px(1.5))
            .h(px(height))
            .bg(palette::editor_connector_color()),
    )
}

fn amber_connector(height: f32) -> impl IntoElement {
    view().w_full().items_center().child(
        view()
            .w(px(1.5))
            .h(px(height))
            .bg(palette::editor_fallback_border()),
    )
}

/// A step's card on the canvas: its number and name, and a badge saying who runs it. A badge that
/// doesn't fit beside the name, such as a long shell command or agent id in a lane or a branch's
/// case, goes on to the next line, where it shrinks to the card's width and is cut with an
/// ellipsis, so the name keeps the card's whole width (BRUK-236).
fn step_card(step: &EditorStep, number: u32, is_selected: bool) -> impl IntoElement {
    let step_id = step.id.clone();
    let test_id = format!("wfe-node-{}", step.id);

    let mut content = view()
        .w_full()
        .px(px(14.0))
        .py(px(11.0))
        .gap(px(5.0))
        .child(
            view()
                .w_full()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(10.0))
                .gap_y(px(5.0))
                .child(
                    view()
                        .flex_grow(1.0)
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            view()
                                .w(px(22.0))
                                .h(px(22.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .items_center()
                                .justify_center()
                                .bg(palette::subtle_surface_bg())
                                .child(
                                    text(number.to_string())
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .tabular_nums()
                                        .text_color(palette::text_muted()),
                                ),
                        )
                        .child(
                            text(step.name.clone())
                                .shrink_and_wrap()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .test_id(&format!("{test_id}-badge"))
                        .flex_shrink(1.0)
                        .min_w(px(0.0))
                        .px(px(8.5))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(palette::divider_color())
                        .bg(palette::subtle_surface_bg())
                        .child(
                            text(step.actor_badge.clone())
                                .shrink_and_truncate()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_muted()),
                        ),
                ),
        );

    if let Some(subtitle) = &step.subtitle {
        content = content.child(
            text(subtitle.clone())
                .pl(px(32.0))
                .app_class("font-mono")
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }

    let card = button()
        .test_id(&test_id)
        .accessibility_label(format!("Step {number}: {}", step.name))
        .on_press(move || {
            store::select_workflow_editor_node(EditorSelection::Step(step_id.clone()))
        })
        .w_full()
        .rounded(px(10.0))
        .bg(palette::card_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.9));

    let card = if is_selected {
        card.border_2()
            .border_color(palette::card_selected_border())
    } else {
        card.border_1().border_color(palette::border_color())
    };

    card.child(content)
}

fn loop_container_card(
    doc: &WorkflowEditorDocument,
    drag: CanvasDrag,
    block: &EditorLoopBlock,
    steps: &[(&EditorStep, Option<DiagramHandler>)],
    is_selected: bool,
) -> impl IntoElement {
    let loop_id_header = block.id.clone();
    let loop_id_footer = block.id.clone();
    let test_id = format!("wfe-node-{}", block.id);

    let area = element_ref();
    let loop_id = block.id.clone();
    let mut list = CanvasList::new(StepList::Loop { loop_id }, area, block.steps.len(), 10.0);
    let mut inner_steps_col = view()
        .element_ref(&area)
        .flex_1()
        .min_w(px(0.0))
        .gap(px(0.0));
    for (idx, (child_step, on_failure)) in steps.iter().enumerate() {
        if idx > 0 {
            inner_steps_col = inner_steps_col.child(vertical_connector(10.0));
        }
        let index = block.steps.iter().position(|step| step.id == child_step.id);
        inner_steps_col = inner_steps_col.child(inner_step_card(
            doc,
            drag,
            &mut list,
            index,
            child_step,
            on_failure.as_ref(),
            0.0,
        ));
    }
    drag.add_list(list);

    let outer = view()
        .w_full()
        .rounded(px(12.0))
        .bg(palette::editor_loop_bg())
        .overflow_hidden();

    let outer = if is_selected {
        outer
            .border_2()
            .border_color(palette::card_selected_border())
    } else {
        outer
            .border_1()
            .border_color(palette::editor_loop_divider())
    };

    outer
        .child(
            button()
                .test_id(&test_id)
                .accessibility_label(format!("Loop: {}", block.name))
                .on_press(move || {
                    store::select_workflow_editor_node(EditorSelection::Loop(
                        loop_id_header.clone(),
                    ));
                })
                .w_full()
                .px(px(14.0))
                .py(px(11.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .hover(|s| s.opacity(0.95))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icons::loop_arrows(palette::link_blue()))
                        // A long name wraps before the pill (BRUK-236).
                        .child(
                            text(block.name.clone())
                                .flex_1()
                                .shrink_and_wrap()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .flex_shrink_0()
                        .px(px(10.0))
                        .py(px(3.5))
                        .rounded_full()
                        .bg(palette::editor_loop_pill_bg())
                        .child(
                            text(block.header_badge_label())
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .tabular_nums()
                                .text_color(palette::link_blue()),
                        ),
                ),
        )
        .child(
            view()
                .w_full()
                .px(px(12.0))
                .pb(px(12.0))
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(icons::loop_return_arrow(palette::card_selected_border()))
                .child(inner_steps_col),
        )
        .child(
            button()
                .accessibility_label("Select loop exit conditions")
                .on_press(move || {
                    store::select_workflow_editor_node(EditorSelection::Loop(
                        loop_id_footer.clone(),
                    ));
                })
                .w_full()
                .border_t_1()
                .border_color(palette::editor_loop_divider())
                .px(px(14.0))
                .py(px(10.0))
                .child(loop_footer_rows(block)),
        )
}

/// What a loop's card says under its steps: when an attempt passes, and when a failed one stops
/// the loop at once, when it can (BRUK-226). A condition too long for the card wraps onto more
/// lines beside its label, which stays level with its first line (BRUK-236).
fn loop_footer_rows(block: &EditorLoopBlock) -> impl IntoElement {
    let mut rows = view().w_full().gap(px(5.0)).child(
        view()
            .test_id("wfe-loop-exit-when")
            .flex_row()
            .items_start()
            .gap(px(6.5))
            .child(icons::check(palette::success_text()))
            .child(
                text("Exit when")
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::success_text()),
            )
            .child(
                text(block.exit_expression())
                    .shrink_and_wrap()
                    .app_class("font-mono")
                    .text_size(px(11.5))
                    .text_color(palette::text_secondary()),
            ),
    );
    if let Some(stops_when) = block.stop_expression() {
        rows = rows.child(
            view()
                .test_id("wfe-loop-stop-when")
                .flex_row()
                .items_start()
                .gap(px(6.5))
                .child(icons::stop_square(palette::pill_error_text()))
                .child(
                    text("Stop when")
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::pill_error_text()),
                )
                .child(
                    text(stops_when)
                        .shrink_and_wrap()
                        .app_class("font-mono")
                        .text_size(px(11.5))
                        .text_color(palette::text_secondary()),
                ),
        );
    }
    rows
}

/// A branch on the canvas (BRUK-173): its name over its cases side by side, each saying when the
/// branch takes it over its steps, and its `else:` last; selecting it edits its cases.
fn branch_container_card(
    doc: &WorkflowEditorDocument,
    drag: CanvasDrag,
    block: &EditorBranchBlock,
    cases: &[Vec<(&EditorStep, Option<DiagramHandler>)>],
    is_selected: bool,
) -> impl IntoElement {
    let branch_id = block.id.clone();
    let mut columns = view().w_full().flex_row().items_start().gap(px(8.0));
    for (idx, steps) in cases.iter().enumerate() {
        let case = (idx < block.cases.len()).then_some(idx);
        let (label, when) = match case {
            Some(index) => (block.case_label(index), block.case_when(index)),
            None => ("else".to_owned(), "otherwise".to_owned()),
        };
        let held = match case {
            Some(index) => block.cases.get(index).map_or(&[][..], |case| &case.steps),
            None => block.else_steps.as_deref().unwrap_or_default(),
        };
        let area = element_ref();
        let branch_list = StepList::Branch {
            branch_id: block.id.clone(),
            case,
        };
        let mut list = CanvasList::new(branch_list, area, held.len(), 6.0);
        let mut column = view()
            .element_ref(&area)
            .test_id(&format!("wfe-branch-case-{}-{label}", block.id))
            .flex_1()
            .min_w(px(0.0))
            .gap(px(6.0))
            .p(px(8.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette::divider_color())
            .bg(palette::card_inset_bg())
            .child(
                text(label)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            )
            // One line, cut in its middle where it's too long for the column: a condition's
            // `steps.<id>.<field>` has nowhere to break, and its end says what it compares
            // (BRUK-236).
            .child(
                text(format!("when {when}"))
                    .shrink_and_truncate_middle()
                    .app_class("font-mono")
                    .text_size(px(11.0))
                    .text_color(palette::text_muted()),
            );
        for (child_step, on_failure) in steps {
            let index = held.iter().position(|step| step.id == child_step.id);
            column = column.child(inner_step_card(
                doc,
                drag,
                &mut list,
                index,
                child_step,
                on_failure.as_ref(),
                6.0,
            ));
        }
        let end = element_ref();
        list.end(end);
        drag.add_list(list);
        let add_to = branch_id.clone();
        column = column.child(
            view().element_ref(&end).child(
                button()
                    .test_id(&format!("wfe-branch-add-step-{}-{idx}", block.id))
                    .accessibility_label("Add step to this case")
                    .on_press(move || {
                        store::add_workflow_editor_branch_step(
                            &add_to,
                            case,
                            StepTypeKind::ClaudeTask,
                        );
                    })
                    .py(px(2.0))
                    .hover(|s| s.opacity(0.8))
                    .active(|s| s.opacity(0.65))
                    .child(
                        text("+ Add step")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::link_blue()),
                    ),
            ),
        );
        columns = columns.child(column);
    }

    let outer = view()
        .w_full()
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .overflow_hidden();
    let outer = if is_selected {
        outer
            .border_2()
            .border_color(palette::card_selected_border())
    } else {
        outer.border_1().border_color(palette::border_color())
    };
    outer
        .child(
            button()
                .test_id(&format!("wfe-node-{}", block.id))
                .accessibility_label(format!("Branch: {}", block.name))
                .on_press(move || {
                    store::select_workflow_editor_node(EditorSelection::Branch(branch_id.clone()));
                })
                .w_full()
                .px(px(14.0))
                .py(px(11.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .hover(|s| s.opacity(0.95))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icons::git_branch(palette::text_muted()))
                        // A long name wraps before what the branch takes (BRUK-236).
                        .child(
                            text(block.name.clone())
                                .flex_1()
                                .shrink_and_wrap()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text("First case that holds")
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                ),
        )
        .child(view().w_full().px(px(12.0)).pb(px(12.0)).child(columns))
}

/// A parallel block on the canvas (BRUK-175): its name over its lanes side by side, each with its
/// id over its steps, which run at once with the other lanes'; selecting it edits its lanes and
/// when it's done.
fn parallel_container_card(
    doc: &WorkflowEditorDocument,
    drag: CanvasDrag,
    block: &EditorParallelBlock,
    lanes: &[Vec<(&EditorStep, Option<DiagramHandler>)>],
    is_selected: bool,
) -> impl IntoElement {
    let block_id = block.id.clone();
    let mut columns = view().w_full().flex_row().items_start().gap(px(8.0));
    for (idx, steps) in lanes.iter().enumerate() {
        let lane_id = block
            .lanes
            .get(idx)
            .map_or_else(String::new, |lane| lane.id.clone());
        let held = block.lanes.get(idx).map_or(&[][..], |lane| &lane.steps);
        let area = element_ref();
        let lane_list = StepList::Lane {
            block_id: block.id.clone(),
            lane: idx,
        };
        let mut list = CanvasList::new(lane_list, area, held.len(), 6.0);
        let mut column = view()
            .element_ref(&area)
            .test_id(&format!("wfe-parallel-lane-{}-{lane_id}", block.id))
            .flex_1()
            .min_w(px(0.0))
            .gap(px(6.0))
            .p(px(8.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(palette::divider_color())
            .bg(palette::card_inset_bg())
            .child(
                text(lane_id)
                    .app_class("font-mono")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            );
        for (child_step, on_failure) in steps {
            let index = held.iter().position(|step| step.id == child_step.id);
            column = column.child(inner_step_card(
                doc,
                drag,
                &mut list,
                index,
                child_step,
                on_failure.as_ref(),
                6.0,
            ));
        }
        let end = element_ref();
        list.end(end);
        drag.add_list(list);
        let add_to = block_id.clone();
        column = column.child(
            view().element_ref(&end).child(
                button()
                    .test_id(&format!("wfe-parallel-add-step-{}-{idx}", block.id))
                    .accessibility_label("Add step to this lane")
                    .on_press(move || {
                        store::add_workflow_editor_parallel_step(
                            &add_to,
                            idx,
                            StepTypeKind::ShellCommand,
                        );
                    })
                    .py(px(2.0))
                    .hover(|s| s.opacity(0.8))
                    .active(|s| s.opacity(0.65))
                    .child(
                        text("+ Add step")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette::link_blue()),
                    ),
            ),
        );
        columns = columns.child(column);
    }

    let outer = view()
        .w_full()
        .rounded(px(12.0))
        .bg(palette::card_bg())
        .overflow_hidden();
    let outer = if is_selected {
        outer
            .border_2()
            .border_color(palette::card_selected_border())
    } else {
        outer.border_1().border_color(palette::border_color())
    };
    outer
        .child(
            button()
                .test_id(&format!("wfe-node-{}", block.id))
                .accessibility_label(format!("Parallel block: {}", block.name))
                .on_press(move || {
                    store::select_workflow_editor_node(EditorSelection::Parallel(block_id.clone()));
                })
                .w_full()
                .px(px(14.0))
                .py(px(11.0))
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .hover(|s| s.opacity(0.95))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icons::parallel_lanes(palette::text_muted()))
                        // A long name wraps before when the block joins (BRUK-236).
                        .child(
                            text(block.name.clone())
                                .flex_1()
                                .shrink_and_wrap()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    text(format!("Joins on {}", block.joins_when()))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_muted()),
                ),
        )
        .child(view().w_full().px(px(12.0)).pb(px(12.0)).child(columns))
}

fn add_step_canvas_button() -> impl IntoElement {
    button()
        .test_id("wfe-canvas-add-step")
        .accessibility_label("Add step")
        .on_press(|| store::add_workflow_editor_step(StepTypeKind::ClaudeTask))
        .h(px(30.0))
        .px(px(14.0))
        .rounded_full()
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .child(icons::plus(palette::text_muted()))
        .child(
            text("Add step")
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
}

// --- Right Pane: Contextual Inspector ---------------------------------------------------

fn right_inspector_pane() -> impl IntoElement {
    let selection = computed(|| store::active_workflow_editor().selected);

    view()
        .test_id("wfe-inspector")
        .w(px(INSPECTOR_WIDTH))
        .flex_shrink_0()
        .bg(palette::sidebar_bg())
        .border_l_1()
        .border_color(palette::border_color())
        .child(
            scroll()
                .flex_1()
                .child(dynamic(move || match selection.get() {
                    EditorSelection::Loop(loop_id) => loop_inspector(&loop_id).into_element(),
                    EditorSelection::Branch(branch_id) => {
                        branch_inspector(&branch_id).into_element()
                    }
                    EditorSelection::Parallel(block_id) => {
                        parallel_inspector(&block_id).into_element()
                    }
                    EditorSelection::Step(step_id) => step_inspector(&step_id).into_element(),
                    EditorSelection::Inputs => inputs_inspector().into_element(),
                })),
        )
}

// --- Loop Inspector (Matches `13 WorkflowEditor.png`) -----------------------------------

fn loop_inspector(loop_id: &str) -> impl IntoElement {
    let id_header = loop_id.to_owned();
    let id_name_val = loop_id.to_owned();
    let id_name_chg = loop_id.to_owned();
    let id_repeat = loop_id.to_owned();
    let id_conds = loop_id.to_owned();
    let id_add_cond = loop_id.to_owned();
    let id_stop = loop_id.to_owned();
    let id_max_val = loop_id.to_owned();
    let id_max_chg = loop_id.to_owned();
    let id_wait = loop_id.to_owned();
    let id_pass = loop_id.to_owned();
    let id_discard = loop_id.to_owned();

    view()
        .w_full()
        .child(
            // Top Inspector header bar: `Loop · wraps steps 2–3`
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette::border_color())
                .child(icons::loop_arrows(palette::link_blue()))
                .child(
                    text(move || {
                        let doc = store::active_workflow_editor();
                        match doc.loop_step_range(&id_header) {
                            Some((first, last)) if first == last => {
                                format!("Loop · wraps step {first}")
                            }
                            Some((first, last)) => format!("Loop · wraps steps {first}–{last}"),
                            None => "Loop · empty".to_owned(),
                        }
                    })
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .p(px(16.0))
                .gap(px(16.0))
                // Name field
                .child(
                    view()
                        .gap(px(6.0))
                        .child(inspector_field_label("Name"))
                        .child(
                            input()
                                .test_id("wfe-loop-name")
                                .value(move || {
                                    store::active_workflow_editor()
                                        .find_loop(&id_name_val)
                                        .map(|l| l.name.clone())
                                        .unwrap_or_default()
                                })
                                .on_change(move |next: &str| {
                                    store::set_workflow_editor_loop_name(&id_name_chg, next);
                                })
                                .h(px(32.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                // Repeat radio group
                .child(loop_repeat_section(id_repeat))
                // Exit when condition builder
                .child(loop_exit_when_section(id_conds, id_add_cond))
                // Stop early when condition builder (BRUK-226)
                .child(loop_stop_when_section(id_stop))
                // Max attempts + Wait between (2-column)
                .child(
                    view()
                        .flex_row()
                        .items_start()
                        .gap(px(10.0))
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(6.0))
                                .child(inspector_field_label("Max attempts"))
                                .child(
                                    input()
                                        .test_id("wfe-loop-max-attempts")
                                        .value(move || {
                                            store::active_workflow_editor()
                                                .find_loop(&id_max_val)
                                                .map(|l| l.max_attempts.to_string())
                                                .unwrap_or_else(|| "5".to_owned())
                                        })
                                        .on_change(move |next: &str| {
                                            store::set_workflow_editor_loop_max_attempts(
                                                &id_max_chg,
                                                next,
                                            );
                                        })
                                        .h(px(32.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::control_bg())
                                        .text_size(px(12.5))
                                        .tabular_nums()
                                        .text_color(palette::text_primary()),
                                ),
                        )
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .gap(px(6.0))
                                .child(inspector_field_label("Wait between"))
                                .child(loop_wait_select(id_wait)),
                        ),
                )
                // Between attempts checkboxes
                .child(loop_between_attempts_section(id_pass, id_discard)),
        )
}

fn loop_repeat_section(loop_id: String) -> impl IntoElement {
    let mut group = view().gap(px(8.0)).child(inspector_field_label("Repeat"));

    for mode in LoopRepeatMode::ALL {
        let mode = *mode;
        let id_check = loop_id.clone();
        let id_press = loop_id.clone();
        let is_selected = move || {
            store::active_workflow_editor()
                .find_loop(&id_check)
                .is_some_and(|l| l.repeat_mode == mode)
        };

        let mut label_row = view().flex_row().items_center().gap(px(6.0)).child(
            text(mode.title())
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        );
        if let Some(hint) = mode.hint() {
            label_row = label_row.child(
                text(hint)
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }

        group = group.child(
            button()
                .test_id(mode.test_id())
                .accessibility_label(mode.title())
                .on_press(move || store::set_workflow_editor_loop_repeat(&id_press, mode))
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .py(px(1.5))
                .active(|s| s.opacity(0.8))
                .child(dynamic(move || radio_dot(is_selected())))
                .child(label_row),
        );
    }

    group
}

fn loop_exit_when_section(loop_id: String, loop_id_add: String) -> impl IntoElement {
    let host = CondHost::Loop(loop_id);
    let host_ids = host.clone();
    // Re-render condition row list only when condition count or IDs change, preserving input focus.
    let condition_ids = computed(move || host_ids.condition_ids(None));

    view()
        .gap(px(8.0))
        .child(inspector_field_label("Exit when"))
        .child(dynamic(move || {
            let ids = condition_ids.get();
            let total = ids.len();
            let mut rows = view().gap(px(7.0));
            for (idx, cond_id) in ids.into_iter().enumerate() {
                rows = rows.child(exit_condition_row(
                    host.clone(),
                    cond_id,
                    idx.to_string(),
                    total > 1,
                ));
            }
            rows
        }))
        .child(
            button()
                .test_id("wfe-exit-add-condition")
                .accessibility_label("Add exit condition")
                .on_press(move || store::add_workflow_editor_exit_condition(&loop_id_add))
                .py(px(2.0))
                .hover(|s| s.opacity(0.8))
                .active(|s| s.opacity(0.65))
                .child(
                    text("+ Add condition (all must pass)")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                ),
        )
}

/// The loop's stop conditions (BRUK-226): once an attempt fails, these end the loop at once as
/// failed. It can have none.
fn loop_stop_when_section(loop_id: String) -> impl IntoElement {
    let host = CondHost::LoopStop(loop_id.clone());
    let host_ids = host.clone();
    let condition_ids = computed(move || host_ids.condition_ids(None));
    let id_holds = loop_id.clone();
    let id_add = loop_id;

    view()
        .gap(px(8.0))
        .child(inspector_field_label("Stop early when"))
        .child(dynamic(move || {
            let ids = condition_ids.get();
            let mut section = view().gap(px(7.0));
            // Whether all or any must hold only matters with more than one.
            if ids.len() > 1 {
                section = section.child(loop_stop_holds(&id_holds));
            }
            for (idx, cond_id) in ids.into_iter().enumerate() {
                section = section.child(exit_condition_row(
                    host.clone(),
                    cond_id,
                    idx.to_string(),
                    true,
                ));
            }
            section
        }))
        .child(
            button()
                .test_id("wfe-stop-add-condition")
                .accessibility_label("Add stop condition")
                .on_press(move || store::add_workflow_editor_stop_condition(&id_add))
                .py(px(2.0))
                .hover(|s| s.opacity(0.8))
                .active(|s| s.opacity(0.65))
                .child(
                    text("+ Add stop condition")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                ),
        )
}

/// Whether all of the loop's stop conditions must hold to stop it, or any one, as a branch's
/// case says it.
fn loop_stop_holds(loop_id: &str) -> impl IntoElement {
    let mut holds = view().flex_row().items_center().gap(px(12.0));
    for (any, title) in [(false, "All of these hold"), (true, "Any of these holds")] {
        let id_check = loop_id.to_owned();
        let id_press = loop_id.to_owned();
        holds = holds.child(
            button()
                .test_id(if any { "wfe-stop-any" } else { "wfe-stop-all" })
                .accessibility_label(format!("Stop when {}", title.to_lowercase()))
                .on_press(move || store::set_workflow_editor_loop_stop_any(&id_press, any))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .active(|s| s.opacity(0.8))
                .child(dynamic(move || {
                    let selected = store::active_workflow_editor()
                        .find_loop(&id_check)
                        .is_some_and(|l| l.stop_any == any);
                    radio_dot(selected)
                }))
                .child(
                    text(title)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    holds
}

/// Whose conditions a condition row edits: a loop's exit conditions, its stop conditions
/// (BRUK-226), which read its steps too, or those of a branch's cases (BRUK-173), which read the
/// steps before the branch.
#[derive(Clone)]
enum CondHost {
    Loop(String),
    LoopStop(String),
    Branch(String),
}

impl CondHost {
    /// The ids of its conditions: for a branch, those of its case of place `case`.
    fn condition_ids(&self, case: Option<usize>) -> Vec<String> {
        let doc = store::active_workflow_editor();
        let conditions = match self {
            Self::Loop(id) => doc.find_loop(id).map(|l| l.exit_conditions.clone()),
            Self::LoopStop(id) => doc.find_loop(id).map(|l| l.stop_conditions.clone()),
            Self::Branch(id) => doc
                .find_branch(id)
                .and_then(|b| b.cases.get(case.unwrap_or(0)))
                .map(|case| case.conditions.clone()),
        };
        conditions
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.id)
            .collect()
    }

    fn find(&self, cond_id: &str) -> Option<LoopExitCondition> {
        let doc = store::active_workflow_editor();
        match self {
            Self::Loop(id) => doc
                .find_loop(id)
                .and_then(|l| l.exit_conditions.iter().find(|c| c.id == cond_id).cloned()),
            Self::LoopStop(id) => doc
                .find_loop(id)
                .and_then(|l| l.stop_conditions.iter().find(|c| c.id == cond_id).cloned()),
            Self::Branch(id) => doc.find_branch(id).and_then(|b| {
                b.cases
                    .iter()
                    .flat_map(|case| &case.conditions)
                    .find(|c| c.id == cond_id)
                    .cloned()
            }),
        }
    }

    /// The steps its conditions read, each `(id, "<number> · <name>")`: a loop's own, or those
    /// before a branch.
    fn steps(&self) -> Vec<(String, String)> {
        let doc = store::active_workflow_editor();
        let steps: Vec<&EditorStep> = match self {
            Self::Loop(id) | Self::LoopStop(id) => doc
                .find_loop(id)
                .map(|l| l.steps.iter().collect())
                .unwrap_or_default(),
            Self::Branch(id) => doc.steps_before_branch(id),
        };
        steps
            .into_iter()
            .map(|step| {
                let num = doc.step_number(&step.id).unwrap_or(1);
                (step.id.clone(), format!("{num} · {}", step.name))
            })
            .collect()
    }

    /// What a condition may read of the step `step_id`: what every step gives, and a module
    /// step's own outputs (BRUK-173).
    fn fields(step_id: &str) -> Vec<ExitField> {
        let mut fields = ExitField::ALL.to_vec();
        let doc = store::active_workflow_editor();
        if let Some(step_type) = doc
            .find_step(step_id)
            .and_then(|step| step.module_step.as_ref())
            .and_then(|module| store::module_step_type(&module.uses))
        {
            fields.extend(
                step_type
                    .descriptor
                    .outputs
                    .iter()
                    .map(|port| ExitField::from_value(&port.id))
                    .filter(|field| matches!(field, ExitField::Named(_))),
            );
        }
        fields
    }

    fn update(
        &self,
        cond_id: &str,
        step_id: Option<String>,
        field: Option<ExitField>,
        operator: Option<ExitOperator>,
        expected: Option<String>,
    ) {
        match self {
            Self::Loop(id) => store::update_workflow_editor_exit_condition(
                id, cond_id, step_id, field, operator, expected,
            ),
            Self::LoopStop(id) => store::update_workflow_editor_stop_condition(
                id, cond_id, step_id, field, operator, expected,
            ),
            Self::Branch(id) => store::update_workflow_editor_branch_condition(
                id, cond_id, step_id, field, operator, expected,
            ),
        }
    }

    fn remove(&self, cond_id: &str) {
        match self {
            Self::Loop(id) => store::remove_workflow_editor_exit_condition(id, cond_id),
            Self::LoopStop(id) => store::remove_workflow_editor_stop_condition(id, cond_id),
            Self::Branch(id) => store::remove_workflow_editor_branch_condition(id, cond_id),
        }
    }

    /// What a screen reader calls its condition's `part`.
    fn label(&self, part: &str) -> String {
        match self {
            Self::Loop(_) => format!("Exit condition {part}"),
            Self::LoopStop(_) => format!("Stop condition {part}"),
            Self::Branch(_) => format!("Case condition {part}"),
        }
    }

    /// The start of its rows' test ids.
    fn test_prefix(&self) -> &'static str {
        match self {
            Self::Loop(_) => "wfe-exit",
            Self::LoopStop(_) => "wfe-stop",
            Self::Branch(_) => "wfe-case-cond",
        }
    }
}

/// One condition: the step it reads, on a line of its own as wide as the inspector, then what of
/// it, how it compares and with what. A step label or an output name too long for its dropdown is
/// cut with an ellipsis before the arrow, so the arrows, the value box and the remove button stay
/// in the inspector (BRUK-236). `key` tells its row's test ids apart.
fn exit_condition_row(
    host: CondHost,
    cond_id: String,
    key: String,
    can_remove: bool,
) -> impl IntoElement {
    let step_select = exit_step_select(host.clone(), cond_id.clone(), &key);
    let field_select = exit_field_select(host.clone(), cond_id.clone(), &key);
    let op_select = exit_operator_select(host.clone(), cond_id.clone(), &key);

    let host_val = host.clone();
    let cid_val = cond_id.clone();
    let host_chg = host.clone();
    let cid_chg = cond_id.clone();
    let prefix = host.test_prefix();
    let val_test_id = format!("{prefix}-val-{key}");

    let mut row = view()
        .w_full()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .child(field_select)
        .child(op_select)
        .child(
            input()
                .test_id(&val_test_id)
                .value(move || {
                    host_val
                        .find(&cid_val)
                        .map(|c| c.expected)
                        .unwrap_or_default()
                })
                .on_change(move |next: &str| {
                    host_chg.update(&cid_chg, None, None, None, Some(next.to_owned()));
                })
                .w(px(38.0))
                .h(px(30.0))
                .px(px(7.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .text_size(px(12.0))
                .tabular_nums()
                .text_color(palette::text_primary()),
        );

    if can_remove {
        let rm_test_id = format!("{prefix}-remove-{key}");
        row = row.child(
            button()
                .test_id(&rm_test_id)
                .accessibility_label("Remove condition")
                .on_press(move || host.remove(&cond_id))
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(5.0))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(icons::close_x(palette::text_muted())),
        );
    }

    view()
        .test_id(&format!("{prefix}-row-{key}"))
        .w_full()
        .gap(px(5.0))
        .child(step_select)
        .child(row)
}

fn exit_step_select(host: CondHost, cond_id: String, key: &str) -> impl IntoElement {
    let host_label = host.clone();
    let cid_label = cond_id.clone();
    let host_items = host.clone();
    let host_val = host.clone();
    let cid_val = cond_id.clone();
    let test_id = format!("{}-step-{key}", host.test_prefix());

    let trigger = view()
        .w_full()
        .h(px(30.0))
        .px(px(7.5))
        .rounded(px(6.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                let step_id = host_label
                    .find(&cid_label)
                    .map(|c| c.step_id)
                    .unwrap_or_default();
                host_label
                    .steps()
                    .into_iter()
                    .find(|(id, _)| *id == step_id)
                    .map_or_else(|| "Step".to_owned(), |(_, label)| label)
            })
            .shrink_and_truncate()
            .text_size(px(11.5))
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(&test_id)
        .accessibility_label(host.label("step"))
        .w_full()
        .items(move || {
            host_items
                .steps()
                .into_iter()
                .map(|(id, label)| SelectItem::new(id, label))
                .collect::<Vec<_>>()
        })
        .value(move || {
            let sid = host_val
                .find(&cid_val)
                .map(|c| c.step_id)
                .unwrap_or_default();
            SelectValue::from(sid)
        })
        .on_change(move |value: &Option<SharedString>| {
            if let Some(val) = value.as_deref() {
                host.update(&cond_id, Some(val.to_owned()), None, None, None);
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger)
}

fn exit_field_select(host: CondHost, cond_id: String, key: &str) -> impl IntoElement {
    let host_label = host.clone();
    let cid_label = cond_id.clone();
    let host_items = host.clone();
    let cid_items = cond_id.clone();
    let host_val = host.clone();
    let cid_val = cond_id.clone();
    let test_id = format!("{}-field-{key}", host.test_prefix());

    let trigger = view()
        .w_full()
        .h(px(30.0))
        .px(px(7.0))
        .rounded(px(6.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(4.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                host_label
                    .find(&cid_label)
                    .map_or_else(|| "exit code".to_owned(), |c| c.field.label().to_owned())
            })
            .shrink_and_truncate()
            .text_size(px(11.5))
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(&test_id)
        .accessibility_label(host.label("field"))
        // The room its line leaves beside the operator, the value and the remove button.
        .flex_1()
        .min_w(px(0.0))
        .items(move || {
            let step_id = host_items
                .find(&cid_items)
                .map(|c| c.step_id)
                .unwrap_or_default();
            CondHost::fields(&step_id)
                .iter()
                .map(|field| SelectItem::new(field.value().to_owned(), field.label().to_owned()))
                .collect::<Vec<_>>()
        })
        .value(move || {
            let val = host_val
                .find(&cid_val)
                .map_or_else(|| "exit_code".to_owned(), |c| c.field.value().to_owned());
            SelectValue::from(val)
        })
        .on_change(move |value: &Option<SharedString>| {
            if let Some(val) = value.as_deref() {
                host.update(&cond_id, None, Some(ExitField::from_value(val)), None, None);
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger)
}

fn exit_operator_select(host: CondHost, cond_id: String, key: &str) -> impl IntoElement {
    let host_label = host.clone();
    let cid_label = cond_id.clone();
    let host_val = host.clone();
    let cid_val = cond_id.clone();
    let test_id = format!("{}-op-{key}", host.test_prefix());

    let trigger = view()
        .h(px(30.0))
        .px(px(6.5))
        .rounded(px(6.5))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(3.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                host_label
                    .find(&cid_label)
                    .map(|c| c.operator.symbol())
                    .unwrap_or("=")
            })
            .text_size(px(11.5))
            .text_color(palette::text_primary()),
        )
        .child(icons::chevron_down(palette::text_muted()));

    select()
        .test_id(&test_id)
        .accessibility_label(host.label("operator"))
        .items(|| {
            ExitOperator::ALL
                .iter()
                .map(|op| SelectItem::new(op.value(), op.symbol()))
                .collect::<Vec<_>>()
        })
        .value(move || {
            let val = host_val
                .find(&cid_val)
                .map(|c| c.operator.value())
                .unwrap_or("eq");
            SelectValue::from(val)
        })
        .on_change(move |value: &Option<SharedString>| {
            if let Some(val) = value.as_deref() {
                host.update(&cond_id, None, None, Some(ExitOperator::from_value(val)), None);
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger)
}

fn loop_wait_select(loop_id: String) -> impl IntoElement {
    let id_label = loop_id.clone();
    let id_val = loop_id.clone();
    let id_chg = loop_id;

    let trigger = view()
        .w_full()
        .h(px(32.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .flex_row()
        .items_center()
        .justify_between()
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(
            text(move || {
                store::active_workflow_editor()
                    .find_loop(&id_label)
                    .map(|l| l.wait_between.label())
                    .unwrap_or("None")
            })
            .text_size(px(12.5))
            .text_color(palette::text_primary()),
        );

    select()
        .test_id("wfe-loop-wait-between")
        .accessibility_label("Wait between attempts")
        .w_full()
        .items(|| {
            LoopWaitBetween::ALL
                .iter()
                .map(|w| SelectItem::new(w.value(), w.label()))
                .collect::<Vec<_>>()
        })
        .value(move || {
            let val = store::active_workflow_editor()
                .find_loop(&id_val)
                .map(|l| l.wait_between.value())
                .unwrap_or("none");
            SelectValue::from(val)
        })
        .on_change(move |value: &Option<SharedString>| {
            if let Some(val) = value.as_deref() {
                store::set_workflow_editor_loop_wait(&id_chg, LoopWaitBetween::from_value(val));
            }
        })
        .cover(false)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .trigger(trigger)
}

fn loop_between_attempts_section(
    loop_id_pass: String,
    loop_id_discard: String,
) -> impl IntoElement {
    let pass_check = loop_id_pass.clone();
    let discard_check = loop_id_discard.clone();

    view()
        .gap(px(9.0))
        .child(inspector_field_label("Between attempts"))
        .child(
            button()
                .test_id("wfe-loop-pass-prev")
                .accessibility_label("Pass the last attempt's outputs to the next one")
                .on_press(move || store::toggle_workflow_editor_loop_pass_previous(&loop_id_pass))
                .w_full()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .active(|s| s.opacity(0.85))
                .child(view().pt(px(1.5)).child(dynamic(move || {
                    let checked = store::active_workflow_editor()
                        .find_loop(&pass_check)
                        .is_some_and(|l| l.pass_previous_outputs);
                    checkbox_box(checked)
                })))
                .child(
                    view()
                        .flex_1()
                        .gap(px(2.0))
                        .child(
                            text("Pass the last attempt's outputs to the next one as")
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text("$loop.previous")
                                .app_class("font-mono")
                                .text_size(px(11.5))
                                .text_color(palette::text_secondary()),
                        ),
                ),
        )
        .child(
            button()
                .test_id("wfe-loop-discard-changes")
                .accessibility_label("Discard file changes before each attempt")
                .on_press(move || {
                    store::toggle_workflow_editor_loop_discard_changes(&loop_id_discard);
                })
                .w_full()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .active(|s| s.opacity(0.85))
                .child(dynamic(move || {
                    let checked = store::active_workflow_editor()
                        .find_loop(&discard_check)
                        .is_some_and(|l| l.discard_file_changes);
                    checkbox_box(checked)
                }))
                .child(
                    text("Discard file changes before each attempt")
                        .flex_1()
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        )
}

/// Whether the shell step `step_id` changes the run's files (BRUK-175): one that doesn't saves as
/// `writes: false`, is checked after it runs, and can run in a parallel block's lane.
fn shell_read_only_toggle(step_id: String) -> impl IntoElement {
    let id_check = step_id.clone();
    button()
        .test_id("wfe-step-read-only")
        .accessibility_label("Doesn't change files")
        .on_press(move || {
            let read_only = store::active_workflow_editor()
                .find_step(&step_id)
                .is_some_and(|s| s.read_only);
            store::set_workflow_editor_step_read_only(&step_id, !read_only);
        })
        .w_full()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .active(|s| s.opacity(0.85))
        .child(view().pt(px(1.5)).child(dynamic(move || {
            let checked = store::active_workflow_editor()
                .find_step(&id_check)
                .is_some_and(|s| s.read_only);
            checkbox_box(checked)
        })))
        .child(
            view()
                .flex_1()
                .gap(px(2.0))
                .child(
                    text("Doesn't change files (writes: false)")
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    text("Bruk checks after it runs, and puts back anything it changed. It can run in a parallel block's lane.")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
}

// --- Parallel Inspector (BRUK-175) ------------------------------------------------------

/// A parallel block's name, when it's done (every lane, or the first to succeed), what a lane that
/// fails does to the others under `join: all`, and its lanes, each with its id.
fn parallel_inspector(block_id: &str) -> impl IntoElement {
    let id_name_val = block_id.to_owned();
    let id_name_chg = block_id.to_owned();
    let id_count = block_id.to_owned();
    let id_lanes = block_id.to_owned();
    let id_add = block_id.to_owned();
    let id_failure_cond = block_id.to_owned();
    let id_failure = block_id.to_owned();
    // Draw the lanes again only when how many there are changes, keeping inputs' focus.
    let lane_count = computed(move || {
        store::active_workflow_editor()
            .find_parallel(&id_count)
            .map_or(0, |b| b.lanes.len())
    });

    let mut joins = view()
        .gap(px(8.0))
        .child(inspector_field_label("Done when"));
    for (join, title, hint) in [
        (
            JoinMode::All,
            "Every lane succeeds",
            "A lane that fails fails the block.",
        ),
        (
            JoinMode::First,
            "One lane succeeds",
            "Bruk stops the other lanes; the block fails only once every lane has.",
        ),
        (
            JoinMode::Pick,
            "A step picks one lane",
            "Every lane runs; then the block's pick steps, in the workflow file, choose the one whose changes it keeps.",
        ),
    ] {
        let id_check = block_id.to_owned();
        let id_press = block_id.to_owned();
        joins = joins.child(
            button()
                .test_id(&format!("wfe-parallel-join-{}", join.as_str()))
                .accessibility_label(title)
                .on_press(move || store::set_workflow_editor_parallel_join(&id_press, join))
                .w_full()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .active(|s| s.opacity(0.85))
                .child(view().pt(px(1.5)).child(dynamic(move || {
                    let selected = store::active_workflow_editor()
                        .find_parallel(&id_check)
                        .is_some_and(|b| b.join == join);
                    radio_dot(selected)
                })))
                .child(
                    view()
                        .flex_1()
                        .gap(px(2.0))
                        .child(
                            text(title)
                                .text_size(px(12.0))
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(hint)
                                .text_size(px(11.5))
                                .text_color(palette::text_muted()),
                        ),
                ),
        );
    }

    view()
        .w_full()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette::border_color())
                .child(icons::parallel_lanes(palette::text_muted()))
                .child(
                    text("Parallel · runs its lanes at once")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .p(px(16.0))
                .gap(px(16.0))
                .child(
                    view()
                        .gap(px(6.0))
                        .child(inspector_field_label("Name"))
                        .child(
                            input()
                                .test_id("wfe-parallel-name")
                                .value(move || {
                                    store::active_workflow_editor()
                                        .find_parallel(&id_name_val)
                                        .map(|b| b.name.clone())
                                        .unwrap_or_default()
                                })
                                .on_change(move |next: &str| {
                                    store::set_workflow_editor_parallel_name(&id_name_chg, next);
                                })
                                .h(px(32.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(joins)
                .child(when(
                    move || {
                        store::active_workflow_editor()
                            .find_parallel(&id_failure_cond)
                            .is_some_and(|b| b.join == JoinMode::All)
                    },
                    move || lane_failure_section(id_failure.clone()),
                ))
                .child(dynamic(move || {
                    let total = lane_count.get();
                    let mut lanes = view().gap(px(10.0)).child(inspector_field_label("Lanes"));
                    for index in 0..total {
                        lanes = lanes.child(parallel_lane_row(id_lanes.clone(), index, total > 1));
                    }
                    lanes
                }))
                .child(
                    button()
                        .test_id("wfe-parallel-add-lane")
                        .accessibility_label("Add lane")
                        .on_press(move || store::add_workflow_editor_parallel_lane(&id_add))
                        .py(px(2.0))
                        .hover(|s| s.opacity(0.8))
                        .active(|s| s.opacity(0.65))
                        .child(
                            text("+ Add lane")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                )
                .child(
                    text(
                        "Lanes read the run's files and don't change them, for now: give their agent steps a read-only agent, and say a shell step doesn't change files.",
                    )
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
                ),
        )
}

/// What a lane that fails does to the parallel block `block_id`'s other lanes, under `join: all`.
fn lane_failure_section(block_id: String) -> impl IntoElement {
    let mut section = view()
        .gap(px(8.0))
        .child(inspector_field_label("When a lane fails"));
    for (failure, title) in [
        (LaneFailure::Cancel, "Stop the other lanes at once"),
        (LaneFailure::Wait, "Let the other lanes finish first"),
    ] {
        let id_check = block_id.clone();
        let id_press = block_id.clone();
        section = section.child(
            button()
                .test_id(&format!("wfe-parallel-lane-failure-{}", failure.as_str()))
                .accessibility_label(title)
                .on_press(move || {
                    store::set_workflow_editor_parallel_lane_failure(&id_press, failure);
                })
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .active(|s| s.opacity(0.8))
                .child(dynamic(move || {
                    let selected = store::active_workflow_editor()
                        .find_parallel(&id_check)
                        .is_some_and(|b| b.on_lane_failure.unwrap_or_default() == failure);
                    radio_dot(selected)
                }))
                .child(
                    text(title)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    section
}

/// The parallel block's lane of place `index` (from 0) in its inspector: its id.
fn parallel_lane_row(block_id: String, index: usize, can_remove: bool) -> impl IntoElement {
    let id_val = block_id.clone();
    let id_chg = block_id.clone();
    let number = index + 1;
    let mut row = view().flex_row().items_center().gap(px(8.0)).child(
        input()
            .test_id(&format!("wfe-parallel-lane-id-{index}"))
            .placeholder(format!("lane-{number}"))
            .value(move || {
                store::active_workflow_editor()
                    .find_parallel(&id_val)
                    .and_then(|b| b.lanes.get(index))
                    .map(|lane| lane.id.clone())
                    .unwrap_or_default()
            })
            .on_change(move |next: &str| {
                store::set_workflow_editor_parallel_lane_id(&id_chg, index, next);
            })
            .flex_1()
            .min_w(px(0.0))
            .h(px(28.0))
            .px(px(8.0))
            .rounded(px(6.5))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .app_class("font-mono")
            .text_size(px(12.0))
            .text_color(palette::text_primary()),
    );
    if can_remove {
        let id_rm = block_id;
        row = row.child(
            button()
                .test_id(&format!("wfe-parallel-remove-lane-{index}"))
                .accessibility_label(format!("Remove lane {number}"))
                .on_press(move || store::remove_workflow_editor_parallel_lane(&id_rm, index))
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(5.0))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(icons::close_x(palette::text_muted())),
        );
    }
    row
}

// --- Branch Inspector (BRUK-173) --------------------------------------------------------

/// A branch's name, its cases in order, each with its id, whether all its conditions or one of
/// them must hold, and its conditions on the steps before it, and whether it has an `else:`.
fn branch_inspector(branch_id: &str) -> impl IntoElement {
    let id_name_val = branch_id.to_owned();
    let id_name_chg = branch_id.to_owned();
    let id_count = branch_id.to_owned();
    let id_cases = branch_id.to_owned();
    let id_add = branch_id.to_owned();
    let id_else_check = branch_id.to_owned();
    let id_else = branch_id.to_owned();
    // Draw the cases again only when how many there are changes, keeping inputs' focus.
    let case_count = computed(move || {
        store::active_workflow_editor()
            .find_branch(&id_count)
            .map_or(0, |b| b.cases.len())
    });

    view()
        .w_full()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette::border_color())
                .child(icons::git_branch(palette::text_muted()))
                .child(
                    text("Branch · runs the first case that holds")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .p(px(16.0))
                .gap(px(16.0))
                .child(
                    view()
                        .gap(px(6.0))
                        .child(inspector_field_label("Name"))
                        .child(
                            input()
                                .test_id("wfe-branch-name")
                                .value(move || {
                                    store::active_workflow_editor()
                                        .find_branch(&id_name_val)
                                        .map(|b| b.name.clone())
                                        .unwrap_or_default()
                                })
                                .on_change(move |next: &str| {
                                    store::set_workflow_editor_branch_name(&id_name_chg, next);
                                })
                                .h(px(32.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(dynamic(move || {
                    let total = case_count.get();
                    let mut cases = view().gap(px(14.0));
                    for index in 0..total {
                        cases =
                            cases.child(branch_case_section(id_cases.clone(), index, total > 1));
                    }
                    cases
                }))
                .child(
                    button()
                        .test_id("wfe-branch-add-case")
                        .accessibility_label("Add case")
                        .on_press(move || store::add_workflow_editor_branch_case(&id_add))
                        .py(px(2.0))
                        .hover(|s| s.opacity(0.8))
                        .active(|s| s.opacity(0.65))
                        .child(
                            text("+ Add case")
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::link_blue()),
                        ),
                )
                .child(
                    button()
                        .test_id("wfe-branch-else")
                        .accessibility_label("Run other steps when no case holds")
                        .on_press(move || store::toggle_workflow_editor_branch_else(&id_else))
                        .w_full()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .active(|s| s.opacity(0.85))
                        .child(view().pt(px(1.5)).child(dynamic(move || {
                            let checked = store::active_workflow_editor()
                                .find_branch(&id_else_check)
                                .is_some_and(|b| b.else_steps.is_some());
                            checkbox_box(checked)
                        })))
                        .child(
                            view()
                                .flex_1()
                                .gap(px(2.0))
                                .child(
                                    text("Run other steps when no case holds (else)")
                                        .text_size(px(12.0))
                                        .text_color(palette::text_primary()),
                                )
                                .child(
                                    text("Without, the run goes on after the branch.")
                                        .text_size(px(11.5))
                                        .text_color(palette::text_muted()),
                                ),
                        ),
                ),
        )
}

/// The branch's case of place `index` (from 0) in its inspector.
fn branch_case_section(branch_id: String, index: usize, can_remove: bool) -> impl IntoElement {
    let host = CondHost::Branch(branch_id.clone());
    let host_ids = host.clone();
    let condition_ids = computed(move || host_ids.condition_ids(Some(index)));
    let id_val = branch_id.clone();
    let id_chg = branch_id.clone();
    let id_add = branch_id.clone();
    let number = index + 1;

    let mut header = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            text(format!("Case {number}"))
                .flex_shrink_0()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::text_primary()),
        )
        .child(
            input()
                .test_id(&format!("wfe-branch-case-id-{index}"))
                .placeholder(format!("case-{number}"))
                .value(move || {
                    store::active_workflow_editor()
                        .find_branch(&id_val)
                        .and_then(|b| b.cases.get(index))
                        .map(|case| case.id.clone())
                        .unwrap_or_default()
                })
                .on_change(move |next: &str| {
                    store::set_workflow_editor_branch_case_id(&id_chg, index, next);
                })
                .flex_1()
                .min_w(px(0.0))
                .h(px(28.0))
                .px(px(8.0))
                .rounded(px(6.5))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::control_bg())
                .app_class("font-mono")
                .text_size(px(12.0))
                .text_color(palette::text_primary()),
        );
    if can_remove {
        let id_rm = branch_id.clone();
        header = header.child(
            button()
                .test_id(&format!("wfe-branch-remove-case-{index}"))
                .accessibility_label(format!("Remove case {number}"))
                .on_press(move || store::remove_workflow_editor_branch_case(&id_rm, index))
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(5.0))
                .items_center()
                .justify_center()
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(icons::close_x(palette::text_muted())),
        );
    }

    let mut holds = view().flex_row().items_center().gap(px(12.0));
    for (any, title) in [(false, "All of these hold"), (true, "Any of these holds")] {
        let id_check = branch_id.clone();
        let id_press = branch_id.clone();
        holds = holds.child(
            button()
                .test_id(&format!(
                    "wfe-branch-case-{}-{index}",
                    if any { "any" } else { "all" }
                ))
                .accessibility_label(title)
                .on_press(move || store::set_workflow_editor_branch_case_any(&id_press, index, any))
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .active(|s| s.opacity(0.8))
                .child(dynamic(move || {
                    let selected = store::active_workflow_editor()
                        .find_branch(&id_check)
                        .and_then(|b| b.cases.get(index))
                        .is_some_and(|case| case.any == any);
                    radio_dot(selected)
                }))
                .child(
                    text(title)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    }

    view()
        .test_id(&format!("wfe-branch-case-{index}"))
        .gap(px(8.0))
        .p(px(10.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(palette::divider_color())
        .child(header)
        .child(holds)
        .child(dynamic(move || {
            let mut rows = view().gap(px(7.0));
            for (idx, cond_id) in condition_ids.get().into_iter().enumerate() {
                rows = rows.child(exit_condition_row(
                    host.clone(),
                    cond_id,
                    format!("{index}-{idx}"),
                    true,
                ));
            }
            rows
        }))
        .child(
            button()
                .test_id(&format!("wfe-branch-add-condition-{index}"))
                .accessibility_label(format!("Add condition to case {number}"))
                .on_press(move || store::add_workflow_editor_branch_condition(&id_add, index))
                .py(px(2.0))
                .hover(|s| s.opacity(0.8))
                .active(|s| s.opacity(0.65))
                .child(
                    text("+ Add condition")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                ),
        )
}

// --- Contextual Inspectors for Steps and Inputs -----------------------------------------

fn step_inspector(step_id: &str) -> impl IntoElement {
    let id_hdr = step_id.to_owned();
    let id_name_val = step_id.to_owned();
    let id_name_chg = step_id.to_owned();
    let id_actor = step_id.to_owned();
    let id_detail_lbl = step_id.to_owned();
    let id_detail_val = step_id.to_owned();
    let id_detail_chg = step_id.to_owned();
    let id_detail_cond = step_id.to_owned();
    let id_module_cond = step_id.to_owned();
    let id_module = step_id.to_owned();
    let id_agent_cond = step_id.to_owned();
    let id_agent_lbl = step_id.to_owned();
    let id_agent_val = step_id.to_owned();
    let id_agent_chg = step_id.to_owned();
    let id_skills_val = step_id.to_owned();
    let id_skills_chg = step_id.to_owned();
    let id_remove = step_id.to_owned();
    let id_read_only_cond = step_id.to_owned();
    let id_read_only = step_id.to_owned();

    view()
        .w_full()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette::border_color())
                // A long step type's title wraps (BRUK-236).
                .child(
                    text(move || {
                        let doc = store::active_workflow_editor();
                        let num = doc.step_number(&id_hdr).unwrap_or(1);
                        let step = doc.find_step(&id_hdr);
                        // A module step is called what its step type is.
                        let kind_label = match step.and_then(|s| s.module_step.as_ref()) {
                            Some(module) => store::module_step_type(&module.uses).map_or_else(
                                || StepTypeKind::ModuleStep.title().to_owned(),
                                |step_type| step_type.descriptor.title,
                            ),
                            None => step.map_or("Step", |s| s.kind.title()).to_owned(),
                        };
                        format!("Step {num} · {kind_label}")
                    })
                    .shrink_and_wrap()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .p(px(16.0))
                .gap(px(14.0))
                .child(
                    view()
                        .gap(px(6.0))
                        .child(inspector_field_label("Name"))
                        .child(
                            input()
                                .test_id("wfe-step-name")
                                .value(move || {
                                    store::active_workflow_editor()
                                        .find_step(&id_name_val)
                                        .map(|s| s.name.clone())
                                        .unwrap_or_default()
                                })
                                .on_change(move |next: &str| {
                                    store::update_workflow_editor_step_name(&id_name_chg, next);
                                })
                                .h(px(32.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                        ),
                )
                .child(
                    view()
                        .gap(px(6.0))
                        .child(inspector_field_label("Runner"))
                        // As tall as its text: a long runner wraps onto more lines inside it,
                        // clear of the fields around it (BRUK-236).
                        .child(
                            view()
                                .test_id("wfe-step-runner")
                                .min_h(px(32.0))
                                .px(px(10.0))
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::divider_color())
                                .bg(palette::card_inset_bg())
                                .justify_center()
                                .child(
                                    text(move || {
                                        store::active_workflow_editor()
                                            .find_step(&id_actor)
                                            .map(|s| s.actor_badge.clone())
                                            .unwrap_or_default()
                                    })
                                    .text_size(px(12.5))
                                    .text_color(palette::text_secondary()),
                                ),
                        ),
                )
                .child(when(
                    move || !is_module_step(&id_detail_cond),
                    move || {
                        let lbl = id_detail_lbl.clone();
                        let val = id_detail_val.clone();
                        let chg = id_detail_chg.clone();
                            view()
                                .gap(px(6.0))
                                .child(
                                    text(move || {
                                        let is_shell = store::active_workflow_editor()
                                            .find_step(&lbl)
                                            .is_some_and(|s| s.kind == StepTypeKind::ShellCommand);
                                        if is_shell { "Command" } else { "Instructions" }
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette::text_muted()),
                                )
                                .child(
                                    input()
                                        .test_id("wfe-step-detail")
                                        .value(move || {
                                            store::active_workflow_editor()
                                                .find_step(&val)
                                                .map(|s| s.detail.clone())
                                                .unwrap_or_default()
                                        })
                                        .on_change(move |next: &str| {
                                            store::update_workflow_editor_step_detail(&chg, next);
                                        })
                                        .h(px(32.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .border_1()
                                        .border_color(palette::border_color())
                                        .bg(palette::control_bg())
                                        .text_size(px(12.0))
                                        .text_color(palette::text_primary()),
                                )
                    },
                ))
                .child(when(
                    move || {
                        store::active_workflow_editor()
                            .find_step(&id_read_only_cond)
                            .is_some_and(|s| s.kind == StepTypeKind::ShellCommand)
                    },
                    move || shell_read_only_toggle(id_read_only.clone()),
                ))
                .child(when(
                    move || is_module_step(&id_module_cond),
                    move || module_step_inputs(id_module.clone()),
                ))
                .child(when(
                    move || {
                        store::active_workflow_editor()
                            .find_step(&id_agent_cond)
                            .is_some_and(|s| {
                                matches!(
                                    s.kind,
                                    StepTypeKind::ClaudeTask
                                        | StepTypeKind::CodexTask
                                        | StepTypeKind::AntigravityTask
                                )
                            })
                    },
                    move || {
                        let lbl = id_agent_lbl.clone();
                        let val = id_agent_val.clone();
                        let chg = id_agent_chg.clone();
                        let skills_val = id_skills_val.clone();
                        let skills_chg = id_skills_chg.clone();
                        let trigger = view()
                            .w_full()
                            .h(px(32.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(palette::border_color())
                            .bg(palette::control_bg())
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .hover(|s| s.bg(palette::subtle_surface_bg()))
                            .child(
                                text(move || {
                                    store::active_workflow_editor()
                                        .find_step(&lbl)
                                        .and_then(|s| s.agent_ref.clone())
                                        .unwrap_or_else(|| "None (inline prompt)".to_owned())
                                })
                                // A long agent id is cut before the arrow (BRUK-236).
                                .shrink_and_truncate()
                                .text_size(px(12.5))
                                .text_color(palette::text_primary()),
                            )
                            .child(icons::chevron_down(palette::text_muted()));

                        view()
                            .gap(px(12.0))
                            .child(
                                view()
                                    .gap(px(6.0))
                                    .child(inspector_field_label("Agent"))
                                    .child(
                                        select()
                                            .test_id("wfe-step-agent")
                                            .accessibility_label("Step agent")
                                            .w_full()
                                            .items(|| {
                                                let mut items = vec![SelectItem::new(
                                                    "",
                                                    "None (inline prompt)",
                                                )];
                                                for agent in store::active_catalog_agents() {
                                                    items.push(SelectItem::new(
                                                        agent.id.clone(),
                                                        format!(
                                                            "{} ({})",
                                                            agent.name,
                                                            agent.origin.badge_label()
                                                        ),
                                                    ));
                                                }
                                                items
                                            })
                                            .value(move || {
                                                let current = store::active_workflow_editor()
                                                    .find_step(&val)
                                                    .and_then(|s| s.agent_ref.clone())
                                                    .unwrap_or_default();
                                                SelectValue::from(current)
                                            })
                                            .on_change(move |value: &Option<SharedString>| {
                                                let next = value
                                                    .as_deref()
                                                    .filter(|s| !s.is_empty());
                                                store::update_workflow_editor_step_agent(
                                                    &chg, next,
                                                );
                                            })
                                            .cover(false)
                                            .placement(Placement::Bottom)
                                            .align(Align::Start)
                                            .offset(px(4.0))
                                            .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
                                            .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
                                            .trigger(trigger),
                                    ),
                            )
                            .child(
                                view()
                                    .gap(px(6.0))
                                    .child(inspector_field_label("Extra skills (comma-separated)"))
                                    .child(
                                        input()
                                            .test_id("wfe-step-skills")
                                            .value(move || {
                                                store::active_workflow_editor()
                                                    .find_step(&skills_val)
                                                    .map(|s| s.skills.join(", "))
                                                    .unwrap_or_default()
                                            })
                                            .on_change(move |next: &str| {
                                                store::update_workflow_editor_step_skills(
                                                    &skills_chg,
                                                    next,
                                                );
                                            })
                                            .placeholder("minimal-diffs, test-verification")
                                            .h(px(32.0))
                                            .px(px(10.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(palette::border_color())
                                            .bg(palette::control_bg())
                                            .text_size(px(12.0))
                                            .text_color(palette::text_primary()),
                                    ),
                            )
                    },
                ))
                // The modules' panels for the step's kind (`inspector.panel`)
                .child(factory_ui_common::module_slots::module_inspector_panels())
                .child(
                    view()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(palette::divider_color())
                        .child(
                            button()
                                .test_id("wfe-step-remove")
                                .accessibility_label("Remove step")
                                .on_press(move || store::remove_workflow_editor_step(&id_remove))
                                .h(px(30.0))
                                .px(px(10.0))
                                .rounded(px(7.0))
                                .border_1()
                                .border_color(palette::border_color())
                                .bg(palette::control_bg())
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(palette::subtle_surface_bg()))
                                .child(
                                    text("Remove step")
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette::destructive_text()),
                                ),
                        ),
                ),
        )
}

/// Whether the step `step_id` is a module step (`step.type`).
fn is_module_step(step_id: &str) -> bool {
    store::active_workflow_editor()
        .find_step(step_id)
        .is_some_and(|step| step.module_step.is_some())
}
/// The inputs of a module step (`step.type`), on a form Bruk draws from its step type's schema,
/// and what the steps after it can read. A step whose type no module that is on provides says so.
fn module_step_inputs(step_id: String) -> impl IntoElement {
    let form = SettingsFormState::new();
    dynamic(move || {
        let doc = store::active_workflow_editor();
        let Some(module) = doc
            .find_step(&step_id)
            .and_then(|step| step.module_step.clone())
        else {
            return view().into_element();
        };
        let Some(step_type) = store::module_step_type(&module.uses) else {
            return view()
                .test_id("wfe-module-step-missing")
                .px(px(10.0))
                .py(px(9.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::border_color())
                .bg(palette::card_inset_bg())
                .child(
                    text(format!(
                        "No module that is on provides the step type \u{201c}{}\u{201d}. Turn its module on in Settings \u{203a} Modules to edit this step; until then it fails when the workflow reaches it.",
                        module.uses
                    ))
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
                )
                .into_element();
        };
        let outputs: Vec<String> = std::iter::once("output".to_owned())
            .chain(
                step_type
                    .descriptor
                    .outputs
                    .iter()
                    .map(|port| port.id.clone()),
            )
            .map(|output| format!("steps.{step_id}.{output}"))
            .collect();
        let change_id = step_id.clone();
        let mut section = view().gap(px(10.0));
        if step_type.schema.is_empty() {
            section = section.child(
                text("This step type has nothing to set.")
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
            );
        } else {
            section = section.child(
                SettingsForm::new(
                    "wfe-module-step",
                    step_type.schema.clone(),
                    module.with.clone().into_iter().collect(),
                    form,
                )
                // The inspector is too narrow for a control beside its label (BRUK-248).
                .stacked()
                .secret_choices(store::pickable_secrets())
                .on_manage_secrets(|| store::open_preferences_tab(PreferencesTab::Secrets))
                .on_change(move |field: &str, value| {
                    store::set_workflow_editor_module_step_input(&change_id, field, value);
                })
                .render(),
            );
        }
        // Each output on the line as long as it fits, the next going on to another line; one too
        // long for the inspector, which has nowhere to break, is cut in its middle, so its step
        // and its own name both show (BRUK-236).
        let last = outputs.len().saturating_sub(1);
        let mut outputs_list = view()
            .test_id("wfe-module-step-outputs")
            .flex_row()
            .flex_wrap()
            .gap_x(px(6.5));
        for (index, output) in outputs.into_iter().enumerate() {
            let output = if index < last {
                format!("{output},")
            } else {
                output
            };
            outputs_list = outputs_list.child(
                text(output)
                    .shrink_and_truncate_middle()
                    .app_class("font-mono")
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }
        section
            .child(
                view()
                    .gap(px(4.0))
                    .child(inspector_field_label("Outputs"))
                    .child(outputs_list),
            )
            .into_element()
    })
}

fn workflow_input_row(index: usize) -> impl IntoElement {
    let mut types = view().flex_row().gap(px(10.0));
    for (kind, label) in [
        (None, "Text"),
        (Some(WorkKind::Issue), "Issue"),
        (Some(WorkKind::PullRequest), "Pull request"),
    ] {
        let id = kind.map_or("string", WorkKind::as_str);
        types = types.child(
            button()
                .test_id(&format!("wfe-input-{index}-{id}"))
                .accessibility_label(label)
                .on_press(move || {
                    store::edit_workflow_editor_inputs(|inputs| {
                        if let Some(input) = inputs.get_mut(index) {
                            input.work_kind = kind;
                        }
                    })
                })
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .child(dynamic(move || {
                    radio_dot(
                        store::active_workflow_editor()
                            .inputs
                            .get(index)
                            .is_some_and(|input| input.work_kind == kind),
                    )
                }))
                .child(
                    text(label)
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        );
    }
    view()
        .gap(px(10.0))
        .pb(px(12.0))
        .border_b_1()
        .border_color(palette::divider_color())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    input()
                        .test_id(&format!("wfe-input-name-{index}"))
                        .placeholder("Input name")
                        .value(move || {
                            store::active_workflow_editor()
                                .inputs
                                .get(index)
                                .map(|input| input.name.clone())
                                .unwrap_or_default()
                        })
                        .on_change(move |name: &str| {
                            store::edit_workflow_editor_inputs(|inputs| {
                                if let Some(input) = inputs.get_mut(index) {
                                    name.clone_into(&mut input.name);
                                }
                            })
                        })
                        .flex_1()
                        .min_w(px(0.0))
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(6.5))
                        .border_1()
                        .border_color(palette::border_color())
                        .bg(palette::control_bg())
                        .app_class("font-mono")
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                )
                .child(
                    button()
                        .test_id(&format!("wfe-input-remove-{index}"))
                        .accessibility_label(format!("Remove input {}", index + 1))
                        .on_press(move || {
                            store::edit_workflow_editor_inputs(|inputs| {
                                if index < inputs.len() {
                                    inputs.remove(index);
                                }
                            })
                        })
                        .w(px(22.0))
                        .h(px(22.0))
                        .items_center()
                        .justify_center()
                        .child(icons::close_x(palette::text_muted())),
                ),
        )
        .child(types)
        .child(
            button()
                .test_id(&format!("wfe-input-required-{index}"))
                .accessibility_label("Required")
                .on_press(move || {
                    store::edit_workflow_editor_inputs(|inputs| {
                        if let Some(input) = inputs.get_mut(index) {
                            input.required = !input.required;
                        }
                    })
                })
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(dynamic(move || {
                    checkbox_box(
                        store::active_workflow_editor()
                            .inputs
                            .get(index)
                            .is_some_and(|input| input.required),
                    )
                }))
                .child(
                    text("Required")
                        .text_size(px(12.0))
                        .text_color(palette::text_primary()),
                ),
        )
}

fn inputs_inspector() -> impl IntoElement {
    let count = computed(|| store::active_workflow_editor().inputs.len());
    view()
        .w_full()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap(px(7.0))
                .px(px(16.0))
                .py(px(12.0))
                .border_b_1()
                .border_color(palette::border_color())
                .child(icons::work_queue(palette::text_secondary()))
                .child(
                    text("Inputs")
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(
            view()
                .p(px(16.0))
                .gap(px(14.0))
                .child(dynamic(move || {
                    let mut rows = view().gap(px(14.0));
                    for index in 0..count.get() {
                        rows = rows.child(workflow_input_row(index));
                    }
                    rows
                }))
                .child(button()
                    .test_id("wfe-input-add")
                    .accessibility_label("Add input")
                    .on_press(|| store::edit_workflow_editor_inputs(|inputs| inputs.push(WorkflowInputSpec::text(""))))
                    .child(text("+ Add input").text_size(px(12.0)).text_color(palette::link_blue())))
                .child(
                    text("Run… asks for these inputs. Intake fills the first matching issue or pull request input by name. Every other required input needs a default.")
                        .test_id("wfe-inputs-note")
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
        )
}

// --- Shared Inspector Primitives --------------------------------------------------------

fn inspector_field_label(label: &'static str) -> impl IntoElement {
    text(label)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_muted())
}

fn radio_dot(selected: bool) -> impl IntoElement {
    let outer = view()
        .w(px(15.0))
        .h(px(15.0))
        .rounded_full()
        .flex_shrink_0()
        .items_center()
        .justify_center();

    if selected {
        outer.bg(palette::nav_active_bg()).child(
            view()
                .w(px(5.5))
                .h(px(5.5))
                .rounded_full()
                .bg(palette::nav_active_fg()),
        )
    } else {
        outer
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::nav_active_fg())
    }
}

fn checkbox_box(checked: bool) -> impl IntoElement {
    view()
        .w(px(15.5))
        .h(px(15.5))
        .rounded(px(4.0))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if checked {
            palette::nav_active_bg()
        } else {
            palette::border_color()
        })
        .bg(if checked {
            palette::nav_active_bg()
        } else {
            palette::nav_active_fg()
        })
        .child(when(
            move || checked,
            || icons::check(palette::nav_active_fg()),
        ))
}
