//! The fields of an agent. Each shows what's set in the agent's own file, and beside it what the
//! agent has from a base or by default, so that neither is taken for the other.

use std::{rc::Rc, sync::Arc};

use factory_store::{
    self as store,
    agent_editor::{self as model, OpenAgent, Reference},
};
use factory_types::{AgentProviderId, ProjectSandboxMode};
use factory_ui_common::{
    context::{compact_tokens, note},
    controls::{button, combobox, input, picker_query, segment, select},
    settings_form::{card, card_divider, secondary_button},
};
use factory_ui_kit::{icons, long_text::TextInRow, palette};
use factory_workflows::{
    DiagnosticSeverity,
    agent_draft::{AgentField, Inherited, InheritedSettings},
    definitions::AgentDef,
    instructions::{InstructionProblem, InstructionSource},
};
use nsh_base::{Combobox, ComboboxApi, SelectItem, SelectValue, editor::Editor};
use nsh_core::{file_dialog::OpenDialog, prelude::*};

use super::{read, tokens::TokenText};

/// The select item for a setting the agent doesn't have.
const NOT_SET: &str = "__not_set__";

pub(super) fn form(instructions: ComponentRef<Editor>) -> impl IntoElement {
    view()
        .test_id("agent-form")
        .w_full()
        .max_w(px(820.0))
        .self_center()
        .p(px(18.0))
        .gap(px(14.0))
        .child(identity())
        .child(instructions_card(instructions))
        .child(sources())
        .child(model_card())
        .child(access())
}

// --- Fields -----------------------------------------------------------------------------

fn slug(field: AgentField) -> &'static str {
    match field {
        AgentField::Id => "id",
        AgentField::Name => "name",
        AgentField::Description => "description",
        AgentField::Extends => "extends",
        AgentField::Instructions => "instructions",
        AgentField::IncludeFiles => "include-files",
        AgentField::Skills => "skills",
        AgentField::Provider => "provider",
        AgentField::Model => "model",
        AgentField::ReasoningEffort => "reasoning-effort",
        AgentField::Sandbox => "sandbox",
        AgentField::RepoInstructions => "repo-instructions",
        AgentField::Subagents => "subagents",
        AgentField::AllowTools => "allow-tools",
        AgentField::DenyTools => "deny-tools",
        AgentField::Mcp => "mcp",
    }
}

fn label(words: impl Into<String>) -> Text {
    text(words.into())
        .text_size(px(13.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette::text_primary())
}

/// A field: its label and what it's for, the control, and what's wrong with it.
fn field(which: AgentField, name: &str, about: &str, control: impl IntoElement) -> View {
    view()
        .test_id(&format!("agent-field-{}", slug(which)))
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(6.0))
        .child(
            view()
                .gap(px(2.0))
                .child(label(name))
                .child(note(about).shrink_and_wrap()),
        )
        .child(control)
        .child(problems(which))
}

fn problems(which: AgentField) -> impl IntoElement {
    let found = read(move |open| {
        open.problems()
            .filter(|problem| problem.field == which)
            .map(|problem| (problem.severity, problem.message.clone()))
            .collect::<Vec<_>>()
    });
    dynamic(move || {
        let found = found.get();
        if found.is_empty() {
            return None;
        }
        let mut list = view()
            .test_id(&format!("agent-problem-{}", slug(which)))
            .gap(px(3.0));
        for (severity, message) in found {
            let error = severity == DiagnosticSeverity::Error;
            let line = text(message)
                .shrink_and_wrap()
                .selectable(true)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM);
            list = list.child(if error {
                line.role(AccessibilityRole::Alert)
                    .text_color(palette::destructive_text())
            } else {
                line.text_color(palette::warning_text())
            });
        }
        Some(list)
    })
}

/// A line that says where a setting comes from.
fn origin_line(which: AgentField, words: impl Fn() -> String + 'static) -> impl IntoElement {
    let words = computed(words);
    text(move || words.get())
        .test_id(&format!("agent-origin-{}", slug(which)))
        .shrink_and_wrap()
        .text_size(px(11.5))
        .text_color(palette::text_subdued())
}

/// "Set here.", "From Implementer: Codex." or what happens when nothing says.
fn setting_origin(set_here: bool, inherited: Option<(String, String)>, default: String) -> String {
    match (inherited, set_here) {
        (Some((value, from)), false) => {
            format!("From {}: {value}.", model::agent_name(&from))
        }
        (Some((value, from)), true) => format!(
            "{} controls this: {value}. An agent can only fill in what its bases leave open.",
            model::agent_name(&from)
        ),
        (None, true) => "Set here.".to_owned(),
        (None, false) => default,
    }
}

fn boxed(field: nsh_core::element::Input) -> nsh_core::element::Input {
    field
        .px(px(9.0))
        .py(px(6.0))
        .min_w(px(0.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::card_inset_bg())
        .rounded(px(7.0))
        .text_size(px(12.5))
        .text_color(palette::text_primary())
}

fn text_input(
    which: AgentField,
    name: &'static str,
    get: fn(&AgentDef) -> &str,
    set: fn(&mut AgentDef, String),
) -> nsh_core::element::Input {
    let value = read(move |open| get(&open.draft.agent).to_owned());
    boxed(input(name))
        .test_id(&format!("agent-{}", slug(which)))
        .value(move || value.get())
        .on_change(move |next: &str| {
            let next = next.to_owned();
            model::change_agent(|agent| set(agent, next));
        })
}

// --- Who it is --------------------------------------------------------------------------

fn identity() -> impl IntoElement {
    let is_new = read(|open| open.draft.is_new());
    card("Agent")
        .child(card_divider())
        .child(field(
            AgentField::Name,
            "Name",
            "What the pickers and runs call it.",
            text_input(
                AgentField::Name,
                "Name",
                |agent| &agent.name,
                |agent, next| agent.name = next,
            ),
        ))
        .child(card_divider())
        .child(dynamic(move || {
            let about = if is_new.get() {
                "Workflows and other agents name it by this, and it's the name of its file. It \
                 can't be changed here after the first save."
            } else {
                "Workflows and other agents name it by this. To change it, make a new agent."
            };
            field(
                AgentField::Id,
                "ID",
                about,
                text_input(
                    AgentField::Id,
                    "ID",
                    |agent| &agent.id,
                    |agent, next| agent.id = next,
                )
                .readonly(!is_new.get())
                .focusable(true)
                .app_class("font-mono"),
            )
        }))
        .child(card_divider())
        .child(field(
            AgentField::Description,
            "Description",
            "What it's for. An agent that can start it as a subagent reads this too.",
            text_input(
                AgentField::Description,
                "Description",
                |agent| &agent.description,
                |agent, next| agent.description = next,
            ),
        ))
}

// --- Instructions -----------------------------------------------------------------------

/// Turns the token backgrounds on and off, in the editor and in the preview.
pub(super) fn show_tokens_toggle(id: &'static str) -> impl IntoElement {
    let shown = read(|open| open.show_tokens);
    segment("Show tokens", move || shown.get())
        .test_id(id)
        .accessibility_label("Show tokens")
        .flex_shrink_0()
        .h(px(26.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(palette::border_color())
        .on_change(|next: &bool| {
            let next = *next;
            model::update_agent_view(|open| open.show_tokens = next);
        })
}

fn instructions_card(handle: ComponentRef<Editor>) -> impl IntoElement {
    let editor = TokenText {
        id: "agent-instructions",
        label: "Instructions",
        text: read(|open| SharedString::from(open.draft.agent.instructions.clone())),
        tokens: read(|open| open.own_tokens().map(Arc::clone)),
        show_tokens: read(|open| open.show_tokens),
        part: None,
        rows: Some((10, 24)),
        on_change: Some(Rc::new(|next: &str| {
            let next = next.to_owned();
            model::change_agent(|agent| agent.instructions = next);
        })),
        handle,
    };
    let bases = computed(|| {
        let mut names = Vec::new();
        model::with_agent_editor(|open| {
            let estimate = open.estimate()?;
            let own = open.draft.agent.canonical_id();
            for base in estimate.agent.lineage.iter().filter(|id| **id != own) {
                names.push(model::agent_name(base));
            }
            Some(())
        });
        names
    });
    card("Instructions").child(card_divider()).child(
        view()
            .test_id("agent-field-instructions")
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        note(
                            "This agent's own instructions, in Markdown. A file or a link \
                                 mentioned here isn't read. To have a file's text in them, add it \
                                 under Included files.",
                        )
                        .flex_1()
                        .shrink_and_wrap(),
                    )
                    .child(show_tokens_toggle("agent-show-tokens")),
            )
            .child(editor.view())
            .child(when(
                move || bases.with(|names| !names.is_empty()),
                move || {
                    text(move || {
                        format!(
                            "The instructions of {} come before these. Preview shows them \
                                 together.",
                            bases.get().join(" and ")
                        )
                    })
                    .test_id("agent-instructions-bases")
                    .shrink_and_wrap()
                    .text_size(px(11.5))
                    .text_color(palette::text_subdued())
                },
            ))
            .child(problems(AgentField::Instructions)),
    )
}

// --- Where more instructions come from ---------------------------------------------------

fn sources() -> impl IntoElement {
    card("Bases, files and skills")
        .child(card_divider())
        .child(field(
            AgentField::Extends,
            "Base agent",
            "This agent gets everything its base has and adds to it. What a base sets stays set.",
            base_picker(),
        ))
        .child(card_divider())
        .child(included_files())
        .child(card_divider())
        .child(
            List {
                which: AgentField::Skills,
                name: "Skills",
                about: "Each skill's text is part of the instructions, after the included files.",
                add: "Add a skill",
                get: |agent| &agent.skills,
                get_mut: |agent| &mut agent.skills,
                inherited: |settings| &settings.skills,
                choices: Some(model::agent_skill_choices),
                find: Some(model::find_skill_reference),
                custom: false,
            }
            .view(),
        )
}

/// A select whose choices can change while it's there, with a line for a value that isn't one of
/// them any more.
fn picker(
    id: &str,
    name: &'static str,
    not_set: &'static str,
    current: Memo<Option<String>>,
    choices: impl Fn() -> Vec<(String, String)> + 'static,
    pick: impl Fn(Option<String>) + 'static,
) -> impl IntoElement {
    let choices = computed(move || {
        let mut all = choices();
        if let Some(value) = current.get()
            && !all.iter().any(|(choice, _)| *choice == value)
        {
            all.push((value.clone(), format!("{value} · unavailable")));
        }
        all
    });
    select()
        .test_id(id)
        .accessibility_label(name)
        .cover(false)
        .offset(px(4.0))
        .popup_class("rounded-lg border border-border bg-popover p-1 shadow-md")
        .item_class("px-2.5 py-1.5 rounded-md text-xs text-popover-foreground focus:bg-accent selected:font-medium")
        .items(move || {
            let mut items = vec![SelectItem::new(NOT_SET, not_set)];
            items.extend(
                choices
                    .get()
                    .into_iter()
                    .map(|(value, name)| SelectItem::new(value, name)),
            );
            items
        })
        .value(move || SelectValue::from(current.get().unwrap_or_else(|| NOT_SET.to_owned())))
        .on_change(move |next: &Option<SharedString>| {
            if let Some(next) = next {
                pick((next.as_str() != NOT_SET).then(|| next.to_string()));
            }
        })
        .trigger(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .h(px(30.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::control_bg())
                .hover(|s| s.bg(palette::subtle_surface_bg()))
                .child(
                    text(move || {
                        let Some(value) = current.get() else {
                            return not_set.to_owned();
                        };
                        choices.with(|all| {
                            all.iter()
                                .find(|(choice, _)| *choice == value)
                                .map_or(value.clone(), |(_, name)| name.clone())
                        })
                    })
                    .flex_1()
                    .shrink_and_truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
                )
                .child(icons::chevron_down(palette::text_muted())),
        )
}

fn base_picker() -> impl IntoElement {
    picker(
        "agent-extends",
        "Base agent",
        "No base",
        read(|open| open.draft.agent.extends.clone()),
        || {
            let mut all: Vec<_> = model::agent_choices()
                .into_iter()
                .map(|agent| {
                    (
                        agent.reference,
                        format!("{} · {}", agent.name, agent.origin),
                    )
                })
                .collect();
            // Another way to name one of these is as good.
            let named = model::with_agent_editor(|open| open.draft.agent.extends.clone()).flatten();
            if let Some(named) = named
                && !all.iter().any(|(reference, _)| *reference == named)
                && let Some(found) = model::find_agent_reference(&named)
            {
                all.push((named, format!("{} · {}", found.name, found.origin)));
            }
            all
        },
        |next| model::change_agent(|agent| agent.extends = next),
    )
}

// --- Lists ------------------------------------------------------------------------------

/// A list of things the agent names, in order. What a base names comes first and stays.
#[derive(Clone, Copy)]
struct List {
    which: AgentField,
    name: &'static str,
    about: &'static str,
    add: &'static str,
    get: fn(&AgentDef) -> &Vec<String>,
    get_mut: fn(&mut AgentDef) -> &mut Vec<String>,
    inherited: fn(&InheritedSettings) -> &Vec<Inherited<String>>,
    /// What can be picked. Without it, people type.
    choices: Option<fn() -> Vec<Reference>>,
    /// Looks up what an entry names, to show its name and whether it's there.
    find: Option<fn(&str) -> Option<Reference>>,
    /// Whether something that isn't one of the choices can be added.
    custom: bool,
}

/// One row. The same value can be there twice in a file written by hand, so its key is the value
/// and how many of the same came before.
#[derive(Clone, PartialEq)]
struct Entry {
    key: (String, usize),
    last: bool,
}

/// The field that adds to a list, which gets the focus when the row that had it is removed.
#[derive(Clone, Copy)]
enum AddField {
    Typed(ElementRef),
    Choice(ComponentRef<Combobox>),
}

impl AddField {
    fn focus(self) {
        match self {
            Self::Typed(field) => field.focus(),
            Self::Choice(field) => {
                if let Some(api) = field.api::<ComboboxApi>() {
                    api.focus();
                }
            }
        }
    }
}

impl List {
    fn id(self, part: &str) -> String {
        format!("agent-{}-{part}", slug(self.which))
    }

    fn insert(self, value: &str) {
        let value = value.trim().to_owned();
        if value.is_empty() {
            return;
        }
        model::change_agent(|agent| {
            let list = (self.get_mut)(agent);
            if !list.contains(&value) {
                list.push(value);
            }
        });
    }

    fn view(self) -> View {
        match self.choices {
            Some(choices) => {
                let field = component_ref();
                let add = self.add_choice(choices, field);
                self.view_with(add, AddField::Choice(field), |_| None)
            }
            None => {
                let field = element_ref();
                self.view_with(self.add_typed(field), AddField::Typed(field), |_| None)
            }
        }
    }

    /// `state` says more about an entry, and whether that's a problem.
    fn view_with(
        self,
        add: impl IntoElement,
        add_field: AddField,
        state: impl Fn(&str) -> Option<(String, bool)> + Copy + 'static,
    ) -> View {
        let inherited = computed(move || (self.inherited)(&model::agent_inherited()).clone());
        let entries = read(move |open| {
            let list = (self.get)(&open.draft.agent);
            list.iter()
                .enumerate()
                .map(|(index, value)| Entry {
                    key: (
                        value.clone(),
                        list[..index].iter().filter(|other| *other == value).count(),
                    ),
                    last: index + 1 == list.len(),
                })
                .collect::<Vec<_>>()
        });
        field(
            self.which,
            self.name,
            self.about,
            view()
                .gap(px(6.0))
                .child(dynamic(move || {
                    self.inherited_rows(&inherited.get(), state)
                }))
                .child(
                    view()
                        .role(AccessibilityRole::List)
                        .label(self.name)
                        .gap(px(4.0))
                        .child(each(
                            move || entries.get(),
                            |entry: &Entry| entry.key.clone(),
                            move |entry, index| self.row(entry, index, add_field, state),
                        )),
                )
                .child(add),
        )
    }

    fn inherited_rows(
        self,
        inherited: &[Inherited<String>],
        state: impl Fn(&str) -> Option<(String, bool)> + Copy + 'static,
    ) -> Option<View> {
        if inherited.is_empty() {
            return None;
        }
        let mut rows = view().test_id(&self.id("inherited")).gap(px(4.0));
        for entry in inherited {
            let from = format!("From {}", model::agent_name(&entry.from));
            rows = rows.child(self.entry_text(&entry.value, Some(from), state));
        }
        Some(rows)
    }

    /// The name of an entry, and what there is to say about it.
    fn entry_text(
        self,
        value: &str,
        from: Option<String>,
        state: impl Fn(&str) -> Option<(String, bool)> + Copy + 'static,
    ) -> View {
        let value = value.to_owned();
        let shown = value.clone();
        let found = computed(move || self.find.map(|find| find(&value)));
        let key = shown.clone();
        let details = computed(move || {
            let mut words: Vec<String> = from.clone().into_iter().collect();
            let mut wrong = false;
            match found.get() {
                Some(Some(found)) => {
                    if found.name != key {
                        words.push(key.clone());
                    }
                    words.push(found.origin);
                }
                Some(None) => {
                    words.push("Not in this project now".to_owned());
                    wrong = true;
                }
                None => {}
            }
            if let Some((state, is_wrong)) = state(&key) {
                words.push(state);
                wrong |= is_wrong;
            }
            (words.join(" · "), wrong)
        });
        view()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(1.0))
            .child(
                text(move || match found.get() {
                    Some(Some(found)) => found.name,
                    _ => shown.clone(),
                })
                .shrink_and_wrap()
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
            )
            .child(when(
                move || details.with(|(words, _)| !words.is_empty()),
                move || {
                    text(move || details.get().0)
                        .shrink_and_wrap()
                        .tabular_nums()
                        .text_size(px(11.5))
                        .text_color(move || {
                            if details.with(|(_, wrong)| *wrong) {
                                palette::warning_text()
                            } else {
                                palette::text_subdued()
                            }
                        })
                },
            ))
    }

    fn row(
        self,
        entry: ReadSignal<Entry>,
        index: ReadSignal<usize>,
        add_field: AddField,
        state: impl Fn(&str) -> Option<(String, bool)> + Copy + 'static,
    ) -> impl IntoElement {
        let (value, before) = entry.with_untracked(|entry| entry.key.clone());
        let tag = match before {
            0 => value.clone(),
            n => format!("{value}-{}", n + 1),
        };
        let act =
            |part: &str, words: &str, icon: AnyElement, change: fn(&mut Vec<String>, usize)| {
                let expected = value.clone();
                let removes = part == "remove";
                button()
                    .test_id(&self.id(&format!("{part}-{tag}")))
                    .accessibility_label(format!("{words} {value}"))
                    .on_press(move || {
                        let index = index.get_untracked();
                        model::change_agent(|agent| {
                            let list = (self.get_mut)(agent);
                            if list.get(index) == Some(&expected) {
                                change(list, index);
                            }
                        });
                        if removes {
                            add_field.focus();
                        }
                    })
                    .size(px(24.0))
                    .flex_shrink_0()
                    .rounded(px(6.0))
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .disabled_style(|s| s.opacity(0.35))
                    .child(icon)
            };
        view()
            .test_id(&self.id(&format!("row-{tag}")))
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(9.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
            .child(self.entry_text(&value, None, state))
            .child(
                act(
                    "up",
                    "Move up",
                    icons::arrow_up(palette::text_secondary()).into_element(),
                    |list, index| {
                        if index > 0 {
                            list.swap(index, index - 1);
                        }
                    },
                )
                .disabled(move || index.get() == 0),
            )
            .child(
                act(
                    "down",
                    "Move down",
                    icons::chevron_down(palette::text_secondary()).into_element(),
                    |list, index| {
                        if index + 1 < list.len() {
                            list.swap(index, index + 1);
                        }
                    },
                )
                .disabled(move || entry.with(|entry| entry.last)),
            )
            .child(act(
                "remove",
                "Remove",
                icons::close_x(palette::text_secondary()).into_element(),
                |list, index| {
                    list.remove(index);
                },
            ))
    }

    /// A box that finds one of `choices` and adds it.
    fn add_choice(
        self,
        choices: fn() -> Vec<Reference>,
        field: ComponentRef<Combobox>,
    ) -> impl IntoElement {
        let left = computed(move || {
            let there = read_now(|open| (self.get)(&open.draft.agent).clone());
            choices()
                .into_iter()
                .filter(|choice| !there.contains(&choice.reference))
                .collect::<Vec<_>>()
        });
        search_box(
            SearchBox {
                field,
                id: self.id("add"),
                name: self.add,
                placeholder: self.add,
                custom: self.custom.then_some("Add"),
            },
            || None,
            move || {
                left.get()
                    .into_iter()
                    .map(|choice| {
                        let words = if choice.origin == "MCP server" {
                            choice.name
                        } else {
                            format!("{} · {}", choice.name, choice.origin)
                        };
                        (choice.reference, words)
                    })
                    .collect()
            },
            move |picked| self.insert(&picked.unwrap_or_default()),
        )
    }

    /// A box to type an entry in.
    fn add_typed(self, field: ElementRef) -> View {
        let typed = signal(String::new());
        let add = move || {
            self.insert(&typed.get_untracked());
            typed.set(String::new());
        };
        view()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                boxed(input(self.add))
                    .element_ref(&field)
                    .test_id(&self.id("add"))
                    .placeholder(self.add)
                    .app_class("font-mono")
                    .flex_1()
                    .value(move || typed.get())
                    .on_change(move |next: &str| typed.set(next.to_owned()))
                    .on_submit(move |_: &str| add()),
            )
            .child(
                secondary_button("Add".to_owned(), add)
                    .test_id(&self.id("add-button"))
                    .accessibility_label(self.add)
                    .disabled(move || typed.with(|typed| typed.trim().is_empty())),
            )
    }
}

/// Reads the agent in the editor inside something that already follows it.
fn read_now<T: Default>(pick: impl FnOnce(&OpenAgent) -> T) -> T {
    model::with_agent_editor(pick).unwrap_or_default()
}

struct SearchBox {
    field: ComponentRef<Combobox>,
    id: String,
    name: &'static str,
    placeholder: &'static str,
    /// What was typed can be taken as it is. This is the verb of the line that offers that.
    custom: Option<&'static str>,
}

/// A box that searches `choices` as people type.
fn search_box(
    search: SearchBox,
    current: impl Fn() -> Option<String> + 'static,
    choices: impl Fn() -> Vec<(String, String)> + 'static,
    pick: impl Fn(Option<String>) + 'static,
) -> impl IntoElement {
    let SearchBox {
        field,
        id,
        name,
        placeholder,
        custom,
    } = search;
    let current = computed(current);
    let choices = computed(choices);
    let query = signal(SharedString::default());
    combobox(name)
        .component_ref(&field)
        .input_test_id(id)
        .placeholder(placeholder)
        .query(move || Some(query.get()))
        .on_query_change(move |typed: &SharedString| {
            let next = picker_query(&query.get_untracked(), typed).to_owned();
            query.set(next.into());
        })
        .on_close(move || query.set(SharedString::default()))
        .value(move || {
            Some(
                current
                    .get()
                    .into_iter()
                    .map(SharedString::from)
                    .collect::<Vec<_>>(),
            )
        })
        .items(move || {
            let mut items: Vec<SelectItem> = choices.with(|choices| {
                choices
                    .iter()
                    .map(|(value, name)| SelectItem::new(value.clone(), name.clone()))
                    .collect()
            });
            if let Some(value) = current.get() {
                if !items.iter().any(|item| item.value.as_str() == value) {
                    items.push(SelectItem::new(value.clone(), value));
                }
                // The clear icon can't be reached with the keyboard.
                items.push(SelectItem::new("", "Not set"));
            }
            let typed = query.get();
            let typed = typed.trim();
            if let Some(verb) = custom
                && !typed.is_empty()
                && !items.iter().any(|item| item.value.as_str() == typed)
            {
                items.push(SelectItem::new(
                    typed.to_owned(),
                    format!("{verb} “{typed}”"),
                ));
            }
            items
        })
        .empty(
            text(move || match query.get().trim() {
                "" => "There's nothing to pick here now.".to_owned(),
                typed => format!("Nothing matches “{typed}”."),
            })
            .p(px(8.0))
            .text_size(px(12.0))
            .text_color(palette::text_muted()),
        )
        .on_change(move |next: &Vec<SharedString>| {
            if let Some(value) = next.first() {
                pick((!value.is_empty()).then(|| value.to_string()));
            }
        })
}

const INCLUDED_FILES: List = List {
    which: AgentField::IncludeFiles,
    name: "Included files",
    about: "The text of each file is part of the instructions, after the agents' own. The files \
            stay where they are, and removing one here doesn't delete it.",
    add: "Path from the project folder, like docs/style.md",
    get: |agent| &agent.include_files,
    get_mut: |agent| &mut agent.include_files,
    inherited: |settings| &settings.include_files,
    choices: None,
    find: None,
    custom: true,
};

/// What the last count found for the file `path`.
fn included_file_state(path: &str) -> Option<(String, bool)> {
    let path = factory_workflows::included_files::normalize_included_path(path)
        .unwrap_or_else(|_| path.to_owned());
    model::with_agent_editor(|open| {
        let estimate = open.estimate()?;
        for problem in &estimate.problems {
            if let InstructionProblem::File {
                path: missing,
                error,
                ..
            } = problem
                && *missing == path
            {
                return Some((format!("Not included: {error}"), true));
            }
        }
        let is_it = |source: &InstructionSource| {
            matches!(source, InstructionSource::File { path: found, .. } if *found == path)
        };
        if estimate.empty.iter().any(is_it) {
            return Some(("Empty".to_owned(), false));
        }
        let part = estimate.parts.iter().find(|part| is_it(&part.source))?;
        Some((
            format!("About {} tokens", compact_tokens(part.tokens as u64)),
            false,
        ))
    })
    .flatten()
}

fn included_files() -> impl IntoElement {
    let field = element_ref();
    let choose = secondary_button("Choose…".to_owned(), || {
        let root = model::with_agent_editor(|open| open.draft.project_root().to_path_buf());
        let Some(root) = root else { return };
        let answer = pick_paths(
            OpenDialog::files()
                .directory(root)
                .title("Include a File")
                .button_label("Include"),
        );
        spawn(async move {
            match answer.await {
                Ok(Some(paths)) => paths.iter().for_each(|path| model::include_file(path)),
                Ok(None) => {}
                Err(err) => store::set_status_message(format!("Couldn't choose a file: {err}")),
            }
        });
    })
    .test_id("agent-include-files-choose")
    .accessibility_label("Choose a file to include");
    let add = view()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(INCLUDED_FILES.add_typed(field).flex_1().min_w(px(0.0)))
        .child(choose);
    INCLUDED_FILES.view_with(add, AddField::Typed(field), included_file_state)
}

// --- Provider and model -----------------------------------------------------------------

fn inherited<T: Clone + PartialEq + 'static>(
    pick: fn(&InheritedSettings) -> &Option<Inherited<T>>,
    show: fn(&T) -> String,
) -> Memo<Option<(String, String)>> {
    computed(move || {
        pick(&model::agent_inherited())
            .as_ref()
            .map(|found| (show(&found.value), found.from.clone()))
    })
}

fn model_card() -> impl IntoElement {
    let provider = read(|open| open.draft.agent.provider.clone());
    let base_provider = inherited(|settings| &settings.provider, store::agent_label);
    let model_name = read(|open| open.draft.agent.model.clone());
    let base_model = inherited(|settings| &settings.model, Clone::clone);
    let effort = read(|open| open.draft.agent.reasoning_effort.clone());
    let base_effort = inherited(|settings| &settings.reasoning_effort, Clone::clone);
    card("Provider and model")
        .child(card_divider())
        .child(field(
            AgentField::Provider,
            "Provider",
            "Which agent runs it. One that isn't set up yet can be saved too.",
            view()
                .gap(px(4.0))
                .child(picker(
                    "agent-provider",
                    "Provider",
                    "Not set",
                    computed(move || provider.get().map(|provider| provider.as_str().to_owned())),
                    || {
                        store::offered_agents()
                            .iter()
                            .map(|agent| (agent.as_str().to_owned(), store::agent_label(agent)))
                            .collect()
                    },
                    |next| {
                        model::change_agent(|agent| {
                            agent.provider = next.and_then(|id| AgentProviderId::new(&id).ok());
                        });
                    },
                ))
                .child(origin_line(AgentField::Provider, move || {
                    setting_origin(
                        provider.with(Option::is_some),
                        base_provider.get(),
                        format!(
                            "Not set, so it's the project's default: {}.",
                            store::agent_label(&store::active_project_settings().default_provider)
                        ),
                    )
                })),
        ))
        .child(card_divider())
        .child(field(
            AgentField::Model,
            "Model",
            "Pick one the provider listed when it was last checked, or type its name.",
            view()
                .gap(px(4.0))
                .child(search_box(
                    SearchBox {
                        field: component_ref(),
                        id: "agent-model".to_owned(),
                        name: "Model",
                        placeholder: "Not set",
                        custom: Some("Use"),
                    },
                    move || model_name.get(),
                    model::agent_model_choices,
                    |next| model::change_agent(|agent| agent.model = next),
                ))
                .child(origin_line(AgentField::Model, move || {
                    setting_origin(
                        model_name.with(Option::is_some),
                        base_model.get(),
                        "Not set, so it's the project's or the provider's default.".to_owned(),
                    )
                })),
        ))
        .child(card_divider())
        .child(field(
            AgentField::ReasoningEffort,
            "Reasoning effort",
            "The levels depend on the provider and the model.",
            view()
                .gap(px(4.0))
                .child(search_box(
                    SearchBox {
                        field: component_ref(),
                        id: "agent-reasoning-effort".to_owned(),
                        name: "Reasoning effort",
                        placeholder: "Not set",
                        custom: Some("Use"),
                    },
                    move || effort.get(),
                    model::agent_effort_choices,
                    |next| model::change_agent(|agent| agent.reasoning_effort = next),
                ))
                .child(origin_line(AgentField::ReasoningEffort, move || {
                    setting_origin(
                        effort.with(Option::is_some),
                        base_effort.get(),
                        "Not set, so it's the provider's default.".to_owned(),
                    )
                })),
        ))
}

// --- What it can do ---------------------------------------------------------------------

fn access() -> impl IntoElement {
    let sandbox = read(|open| open.draft.agent.sandbox);
    let base_sandbox = inherited(|settings| &settings.sandbox, |mode| mode.label().to_owned());
    let repo = read(|open| open.draft.agent.include_repo_instructions);
    let on_off = |on: bool| if on { "On" } else { "Off" }.to_owned();
    let base_repo = inherited(
        |settings| &settings.include_repo_instructions,
        |on| if *on { "On" } else { "Off" }.to_owned(),
    );
    let list = |which, name, about, add, get, get_mut, inherited| List {
        which,
        name,
        about,
        add,
        get,
        get_mut,
        inherited,
        choices: None,
        find: None,
        custom: true,
    };
    card("Access and tools")
        .child(card_divider())
        .child(field(
            AgentField::Sandbox,
            "Sandbox",
            "What it can write to.",
            view()
                .gap(px(4.0))
                .child(picker(
                    "agent-sandbox",
                    "Sandbox",
                    "Not set",
                    computed(move || sandbox.get().map(|mode| mode.label().to_owned())),
                    || {
                        ProjectSandboxMode::ALL
                            .iter()
                            .map(|mode| (mode.label().to_owned(), mode.label().to_owned()))
                            .collect()
                    },
                    |next| {
                        let mode = ProjectSandboxMode::ALL
                            .iter()
                            .copied()
                            .find(|mode| Some(mode.label()) == next.as_deref());
                        model::change_agent(|agent| agent.sandbox = mode);
                    },
                ))
                .child(origin_line(AgentField::Sandbox, move || {
                    setting_origin(
                        sandbox.get().is_some(),
                        base_sandbox.get(),
                        format!(
                            "Not set, so it's the project's: {}.",
                            store::active_project_settings().sandbox_mode.label()
                        ),
                    )
                })),
        ))
        .child(card_divider())
        .child(field(
            AgentField::RepoInstructions,
            "Repository instructions",
            "Whether the provider also reads the repository's own files, such as AGENTS.md and \
             CLAUDE.md, and hears about the repository's skills.",
            view()
                .gap(px(4.0))
                .child(picker(
                    "agent-repo-instructions",
                    "Repository instructions",
                    "Not set",
                    computed(move || repo.get().map(on_off)),
                    move || [true, false].map(|on| (on_off(on), on_off(on))).to_vec(),
                    |next| {
                        model::change_agent(|agent| {
                            agent.include_repo_instructions = next.map(|value| value == "On");
                        });
                    },
                ))
                .child(origin_line(AgentField::RepoInstructions, move || {
                    setting_origin(
                        repo.get().is_some(),
                        base_repo.get(),
                        "Not set, so they're on.".to_owned(),
                    )
                })),
        ))
        .child(card_divider())
        .child(
            List {
                which: AgentField::Subagents,
                name: "Subagents",
                about: "Agents it can start. Each has its own instructions, which aren't part of \
                        these.",
                add: "Add a subagent",
                get: |agent| &agent.subagents,
                get_mut: |agent| &mut agent.subagents,
                inherited: |settings| &settings.subagents,
                choices: Some(model::agent_choices),
                find: Some(model::find_agent_reference),
                custom: false,
            }
            .view(),
        )
        .child(card_divider())
        .child(
            List {
                choices: Some(model::agent_mcp_choices),
                ..list(
                    AgentField::Mcp,
                    "MCP servers",
                    "The servers it needs from the project's MCP file. With none named, it gets \
                     every server.",
                    "Add an MCP server",
                    |agent| &agent.mcp,
                    |agent| &mut agent.mcp,
                    |settings| &settings.mcp,
                )
            }
            .view(),
        )
        .child(card_divider())
        .child(
            list(
                AgentField::AllowTools,
                "Allowed tools",
                "With any here, it can use only these.",
                "Allow a tool",
                |agent| &agent.tools.allow,
                |agent| &mut agent.tools.allow,
                |settings| &settings.allow_tools,
            )
            .view(),
        )
        .child(card_divider())
        .child(
            list(
                AgentField::DenyTools,
                "Denied tools",
                "Tools it can't use, even when they're allowed above.",
                "Deny a tool",
                |agent| &agent.tools.deny,
                |agent| &mut agent.tools.deny,
                |settings| &settings.deny_tools,
            )
            .view(),
        )
}
