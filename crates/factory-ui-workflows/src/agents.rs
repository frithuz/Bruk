//! The project's agents: its own, and the built-in, module and definition pack ones it can use as
//! they are or as bases. Its own open in the editor. The others are only shown.

use factory_store::{
    self as store,
    agent_editor::{self as model, AgentList, AgentRow, UnsavedAgent},
};
use factory_ui_common::{
    context::note,
    controls::{button, detail_tab, detail_tabs},
    held_back::{notice_banner, state_pill},
    settings_form::{primary_button, secondary_button},
    split::with_list,
};
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row, wrapping_mono_block},
    palette,
};
use factory_workflows::definitions::DefinitionOrigin;
use nsh_core::prelude::*;

/// Controls shown in the window's header with the list.
pub fn agents_header_controls() -> impl IntoElement {
    nsh_base::toolbar_group()
        .accessibility_label("Agent list actions")
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(when(
            || !store::demo_mode(),
            || {
                secondary_button("Reload".to_owned(), store::reload_active_project_catalog)
                    .test_id("agents-reload")
                    .accessibility_label("Reload .agents/bruk")
            },
        ))
        .child(
            primary_button("New Agent".to_owned(), || model::new_agent(None))
                .test_id("agents-new")
                .disabled(|| model::agents_read_only_reason().is_some()),
        )
}

pub fn agents_view() -> impl IntoElement {
    let list = computed(model::agent_list);
    view()
        .test_id("agents-page")
        .flex_1()
        .min_h(px(0.0))
        .bg(palette::canvas_bg())
        .child(with_list(
            "Agent list width",
            list_panel(list),
            details(),
            272.0,
            210.0,
            380.0,
        ))
}

fn heading(words: impl Into<String>) -> Text {
    text(words.into())
        .role(AccessibilityRole::Header)
        .px(px(8.0))
        .pt(px(10.0))
        .pb(px(3.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette::text_muted())
}

/// The sections of the list. A definition pack is named in its rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Project,
    BuiltIn,
    Modules,
}

impl Section {
    fn of(origin: &DefinitionOrigin) -> Self {
        match origin {
            DefinitionOrigin::Project { .. } => Self::Project,
            DefinitionOrigin::BuiltIn => Self::BuiltIn,
            DefinitionOrigin::Module { .. } | DefinitionOrigin::InstalledModule { .. } => {
                Self::Modules
            }
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Project => "This project",
            Self::BuiltIn => "Built-in",
            Self::Modules => "Modules and definition packs",
        }
    }
}

fn list_panel(list: Memo<AgentList>) -> impl IntoElement {
    let section = move |which: Section| {
        let rows = computed(move || {
            list.with(|list| {
                list.agents
                    .iter()
                    .filter(|row| Section::of(&row.agent.origin) == which)
                    .cloned()
                    .collect::<Vec<_>>()
            })
        });
        when(
            move || rows.with(|rows| !rows.is_empty()),
            move || {
                view().child(heading(which.name())).child(each(
                    move || rows.get(),
                    |row: &AgentRow| row.agent.canonical_id(),
                    move |row, _| agent_row(row),
                ))
            },
        )
    };
    view()
        .test_id("agents-list")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .bg(palette::header_bg())
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                view()
                    .px(px(8.0))
                    .pb(px(12.0))
                    .gap(px(2.0))
                    .child(dynamic(|| {
                        model::agents_read_only_reason().map(|reason| {
                            note(reason)
                                .test_id("agents-read-only")
                                .shrink_and_wrap()
                                .px(px(8.0))
                                .pt(px(10.0))
                        })
                    }))
                    .child(dynamic(move || {
                        unloaded(&list.with(|list| list.unloaded.clone()))
                    }))
                    .child(when(
                        move || list.with(|list| !list.unsaved.is_empty()),
                        move || {
                            view().child(heading("Not saved yet")).child(each(
                                move || list.with(|list| list.unsaved.clone()),
                                |agent: &UnsavedAgent| agent.number,
                                move |agent, _| unsaved_row(agent),
                            ))
                        },
                    ))
                    .child(when(
                        move || {
                            list.with(|list| {
                                !list
                                    .agents
                                    .iter()
                                    .any(|row| Section::of(&row.agent.origin) == Section::Project)
                            })
                        },
                        || {
                            view().child(heading(Section::Project.name())).child(
                                note(
                                    "No agents of its own yet. Make one, or base one on an agent \
                                     below.",
                                )
                                .shrink_and_wrap()
                                .px(px(8.0)),
                            )
                        },
                    ))
                    .child(
                        detail_tabs("Agents")
                            .test_id("agents-tabs")
                            .gap(px(2.0))
                            .child(section(Section::Project))
                            .child(section(Section::BuiltIn))
                            .child(section(Section::Modules)),
                    ),
            ),
        )
}

fn unloaded(files: &[(String, String)]) -> Option<View> {
    if files.is_empty() {
        return None;
    }
    let words = files
        .iter()
        .map(|(path, reason)| format!("{path}: {reason}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(
        view()
            .pt(px(10.0))
            .child(notice_banner("agents-unloaded", "Didn't load", words)),
    )
}

fn unsaved_row(agent: ReadSignal<UnsavedAgent>) -> impl IntoElement {
    let number = agent.with_untracked(|agent| agent.number);
    let name = move || {
        agent.with(|agent| match agent.name.as_str() {
            "" => "New agent".to_owned(),
            name => name.to_owned(),
        })
    };
    button()
        .test_id(&format!("agents-unsaved-{number}"))
        .accessibility_label(move || Some(format!("Continue {}", name()).into()))
        .on_press(move || model::continue_unsaved_agent(number))
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .px(px(9.0))
        .py(px(7.0))
        .rounded(px(7.0))
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .child(icons::pencil(palette::text_muted()))
        .child(
            text(name)
                .shrink_and_truncate()
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
}

fn agent_row(row: ReadSignal<AgentRow>) -> impl IntoElement {
    let canonical = row.with_untracked(|row| row.agent.canonical_id());
    let slug = canonical.replace('/', "-");
    let key = canonical.clone();
    let selected = computed(move || {
        model::selected_agent().is_some_and(|row| row.agent.canonical_id() == key)
    });
    detail_tab(move || {
        Some(SharedString::from(row.with(|row| {
            let mut label = format!("{}, {}", row.agent.name, row.agent.origin.badge_label());
            if row.unsaved {
                label.push_str(", unsaved changes");
            }
            label
        })))
    })
    .test_id(&format!("agents-row-{slug}"))
    .selected(move || selected.get())
    .on_press(move || model::select_agent(Some(canonical.clone())))
    .px(px(9.0))
    .py(px(6.0))
    .gap(px(1.0))
    .rounded(px(7.0))
    .bg(move || {
        if selected.get() {
            palette::card_selected_bg()
        } else {
            palette::transparent()
        }
    })
    .hover(|s| s.bg(palette::subtle_surface_bg()))
    .child(
        view()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(
                text(move || row.with(|row| row.agent.name.clone()))
                    .shrink_and_truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
            .child(when(
                move || row.with(|row| row.unsaved),
                || state_pill("agents-row-unsaved", "Unsaved"),
            ))
            .child(when(
                move || row.with(|row| row.base_problem.is_some()),
                || {
                    view()
                        .flex_shrink_0()
                        .child(icons::alert_circle(palette::warning_icon()))
                },
            )),
    )
    .child(
        text(move || {
            row.with(|row| match (&row.agent.origin, &row.replaces) {
                (DefinitionOrigin::Module { .. } | DefinitionOrigin::InstalledModule { .. }, _) => {
                    row.agent.origin.badge_label()
                }
                (_, Some(other)) => format!("{} · replaces {other}", row.agent.id),
                _ => row.agent.id.clone(),
            })
        })
        .shrink_and_truncate()
        .text_size(px(11.5))
        .text_color(palette::text_subdued()),
    )
}

// --- Details ----------------------------------------------------------------------------

fn details() -> impl IntoElement {
    let selected = computed(model::selected_agent);
    view()
        .test_id("agents-details")
        .role(AccessibilityRole::TabPanel)
        .label("Agent")
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .child(dynamic(move || match selected.get() {
            Some(row) => agent_details(&row).into_element(),
            None => view()
                .p(px(18.0))
                .child(
                    note("Pick an agent to see its settings and instructions.").shrink_and_wrap(),
                )
                .into_element(),
        }))
}

fn agent_details(row: &AgentRow) -> impl IntoElement + use<> {
    let agent = &row.agent;
    let canonical = agent.canonical_id();
    let mut actions = view().flex_row().flex_wrap().gap(px(8.0));
    if row.editable() {
        let canonical = canonical.clone();
        actions = actions.child(
            primary_button("Edit".to_owned(), move || model::edit_agent(&canonical))
                .test_id("agents-edit"),
        );
    }
    let base = if row.editable() {
        agent.id.clone()
    } else {
        canonical.clone()
    };
    actions = actions.child(
        secondary_button("New Agent on This Base".to_owned(), move || {
            model::new_agent(Some(base.clone()));
        })
        .test_id("agents-extend")
        .disabled(|| model::agents_read_only_reason().is_some()),
    );
    let mut page = view()
        .p(px(18.0))
        .gap(px(14.0))
        .max_w(px(820.0))
        .child(
            view()
                .gap(px(4.0))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            text(agent.name.clone())
                                .test_id("agents-details-name")
                                .role(AccessibilityRole::Header)
                                .shrink_and_wrap()
                                .text_size(px(16.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette::text_primary()),
                        )
                        .child(
                            text(agent.origin.badge_label())
                                .test_id("agents-details-origin")
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(palette::subtle_surface_bg())
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette::text_secondary()),
                        ),
                )
                .child(
                    text(agent.description.clone())
                        .shrink_and_wrap()
                        .selectable(true)
                        .text_size(px(12.5))
                        .text_color(palette::text_secondary()),
                ),
        )
        .child(actions);
    if !row.editable() {
        page = page.child(
            note(
                "Bruk, a module or a definition pack provides this agent, so it can't be changed \
                 here. A new agent on this base gets all of it and adds to it.",
            )
            .test_id("agents-details-read-only")
            .shrink_and_wrap(),
        );
    }
    if let Some(problem) = &row.base_problem {
        page = page.child(notice_banner(
            "agents-details-problem",
            "Its base is missing",
            problem.clone(),
        ));
    }
    page = page.child(settings(row));
    let body = agent.instructions.trim_end();
    page = page.child(
        text("Its own instructions")
            .role(AccessibilityRole::Header)
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    page = page.child(if body.is_empty() {
        note("None.").into_element()
    } else {
        view()
            .test_id("agents-details-instructions")
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
            .p(px(12.0))
            .child(wrapping_mono_block(
                0.0,
                [text(body.to_owned())
                    .selectable(true)
                    .text_size(px(12.0))
                    .text_color(palette::text_primary())],
            ))
            .into_element()
    });
    scroll().flex_1().min_h(px(0.0)).child(page)
}

/// What the agent runs with, from it and its bases.
fn settings(row: &AgentRow) -> impl IntoElement + use<> {
    let agent = &row.agent;
    let resolved = model::resolved_agent(&agent.canonical_id()).ok();
    let mut list = view().test_id("agents-details-settings").gap(px(6.0));
    let mut add = |name: &'static str, value: String| {
        list = std::mem::replace(&mut list, view())
            .child(label_value_row(name, text(value).selectable(true)).label_width(150.0));
    };
    add("ID", agent.canonical_id());
    add(
        "File",
        agent
            .origin
            .display_path("agents", &format!("{}.md", agent.id)),
    );
    if let Some(base) = &agent.extends {
        let bases = resolved.as_ref().map(|resolved| {
            let mut names: Vec<String> = resolved
                .lineage
                .iter()
                .filter(|id| **id != resolved.canonical_id)
                .map(|id| format!("{} ({id})", model::agent_name(id)))
                .collect();
            names.reverse();
            names.join(", on ")
        });
        add("Base", bases.unwrap_or_else(|| base.clone()));
    }
    if let Some(resolved) = resolved {
        let or_default = |value: Option<String>| value.unwrap_or_else(|| "Not set".to_owned());
        add(
            "Provider",
            or_default(resolved.provider.as_ref().map(store::agent_label)),
        );
        add("Model", or_default(resolved.model.clone()));
        add(
            "Reasoning effort",
            or_default(resolved.reasoning_effort.clone()),
        );
        add(
            "Sandbox",
            or_default(resolved.sandbox.map(|mode| mode.label().to_owned())),
        );
        add(
            "Repository instructions",
            if resolved.include_repo_instructions {
                "On"
            } else {
                "Off"
            }
            .to_owned(),
        );
        let files: Vec<String> = resolved
            .include_files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        for (name, values) in [
            ("Included files", &files),
            ("Skills", &resolved.skills),
            ("Subagents", &resolved.subagents),
            ("MCP servers", &resolved.mcp),
            ("Allowed tools", &resolved.tools.allow),
            ("Denied tools", &resolved.tools.deny),
        ] {
            if !values.is_empty() {
                add(name, values.join(", "));
            }
        }
    }
    list
}
