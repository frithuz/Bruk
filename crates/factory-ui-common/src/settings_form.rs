//! Settings pages drawn from a module's declarative [`SettingsSchema`].
//!
//! Modules never depend on Bruk's UI: they describe a page as sections of typed fields, read-only
//! rows, callouts and buttons, and Bruk draws it with its own controls. The same renderer serves
//! agent settings pages (Settings › Providers) and, later, the other places modules contribute
//! settings to (Settings › Modules panes, issue backends, step types).
//!
//! The form only draws and reports: [`SettingsForm::on_change`] gets a field's new value (or
//! `None` to go back to its default) and [`SettingsForm::on_action`] an action button's id; the
//! caller saves and runs them. Text people are still typing lives in [`SettingsFormState`],
//! which the caller creates once, outside anything drawn again, so it survives redraws.
//!
//! Test ids start with the form's prefix: `<prefix>-<field>` is a field's control (its switch,
//! pop-up button or text box), `<prefix>-<field>-save` saves typed text,
//! `<prefix>-<field>-option-<value>` is a choice (for a secret picker, the value is the secret's
//! reference), `<prefix>-<field>-filter` the box that narrows a long pop-up's choices and
//! `<prefix>-<field>-no-match` what it says when none match, `<prefix>-<field>-none` clears a
//! secret picker, `<prefix>-<field>-manage` opens Bruk's secrets, `<prefix>-action-<id>` a
//! button, `<prefix>-notice-<id>` a callout, `<prefix>-info-<id>` a read-only row and
//! `<prefix>-section-<id>` a section.
//!
//! A pop-up with [`FILTER_FROM`] choices or more starts with a filter box: typing narrows it to
//! the choices with the text in their label, value, description or group, ignoring case. It is
//! empty each time the pop-up opens.
//!
//! A secret picker lists the secrets the caller passes to [`SettingsForm::secret_choices`] (their
//! names only: the form never sees a secret's value), and keeps the reference of the one picked.

use std::{collections::BTreeMap, rc::Rc};

use factory_module_api::settings::{
    Field, FieldKind, FieldProblem, InfoRow, Notice, NoticeTone, SelectChoice, SettingAction,
    SettingsItem, SettingsMap, SettingsSchema, SettingsSection,
};
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row},
    palette,
};
use nsh_base::{button, input};
use nsh_core::{file_dialog::OpenDialog, prelude::*};
use serde_json::Value;

/// What a settings form keeps between redraws: text being typed, which pop-up is open and what
/// its filter box holds, and which destructive button is waiting for confirmation. Create it
/// once, outside anything drawn again.
#[derive(Clone, Copy)]
pub struct SettingsFormState {
    drafts: Signal<BTreeMap<String, String>>,
    errors: Signal<BTreeMap<String, String>>,
    open_choice: Signal<Option<String>>,
    /// What's typed in the open pop-up's filter box: one pop-up is open at a time.
    choice_filter: Signal<String>,
    confirming: Signal<Option<String>>,
}

impl SettingsFormState {
    /// Clear drafts and open controls before showing another connection's fields.
    pub fn reset(self) {
        self.drafts.set(BTreeMap::new());
        self.errors.set(BTreeMap::new());
        self.open_choice.set(None);
        self.choice_filter.set(String::new());
        self.confirming.set(None);
    }

    pub fn new() -> Self {
        Self {
            drafts: signal(BTreeMap::new()),
            errors: signal(BTreeMap::new()),
            open_choice: signal(None),
            choice_filter: signal(String::new()),
            confirming: signal(None),
        }
    }
}

impl Default for SettingsFormState {
    fn default() -> Self {
        Self::new()
    }
}

/// How many choices a pop-up has before it starts with a filter box. Shorter ones, such as a
/// sign-in method or an effort level, are read at a glance.
pub const FILTER_FROM: usize = 8;

/// The most of its row a control takes beside its label, so the label keeps some room however
/// long what the control shows: past it, a pop-up's text is cut with an ellipsis and a text box
/// shrinks.
pub(crate) const CONTROL_MAX_SHARE: f32 = 0.6;

/// The width of a one-line text box where it has room; it shrinks where it hasn't.
const TEXT_BOX_WIDTH: f32 = 220.0;

/// The width of a read-only row's label column where the row has room ([`label_value_row`]).
const INFO_LABEL_WIDTH: f32 = 148.0;

/// Where a field's control sits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlPlace {
    /// At the right of its label, taking at most [`CONTROL_MAX_SHARE`] of the row.
    Beside,
    /// Under its label and description ([`SettingsForm::stacked`]).
    Under,
}

type OnChange = Rc<dyn Fn(&str, Option<Value>)>;
type OnAction = Rc<dyn Fn(&str)>;
type OnManageSecrets = Rc<dyn Fn()>;

/// A settings page drawn from a schema.
pub struct SettingsForm {
    prefix: String,
    schema: SettingsSchema,
    values: SettingsMap,
    problems: Vec<FieldProblem>,
    hints: BTreeMap<String, String>,
    action_running: Option<String>,
    disabled: bool,
    state: SettingsFormState,
    on_change: OnChange,
    on_action: OnAction,
    secret_choices: Vec<SelectChoice>,
    on_manage_secrets: Option<OnManageSecrets>,
    stacked: bool,
}

impl SettingsForm {
    /// A form for `schema` showing the saved `values` (defaults are filled in for drawing).
    pub fn new(
        prefix: impl Into<String>,
        schema: SettingsSchema,
        values: SettingsMap,
        state: SettingsFormState,
    ) -> Self {
        Self {
            prefix: prefix.into(),
            schema,
            values,
            problems: Vec::new(),
            hints: BTreeMap::new(),
            action_running: None,
            disabled: false,
            state,
            on_change: Rc::new(|_, _| {}),
            on_action: Rc::new(|_| {}),
            secret_choices: Vec::new(),
            on_manage_secrets: None,
            stacked: false,
        }
    }

    /// Puts each field's control under its label and description rather than beside them, for a
    /// form in a narrow place such as the workflow editor's inspector, where a label beside a text
    /// box would have almost no room. A switch stays beside its label, which wraps there.
    pub fn stacked(mut self) -> Self {
        self.stacked = true;
        self
    }

    /// The secrets a secret picker field offers: each choice's value is the reference the field
    /// keeps, its label the secret's name, and its description and group what to show beside it.
    pub fn secret_choices(mut self, choices: Vec<SelectChoice>) -> Self {
        self.secret_choices = choices;
        self
    }

    /// Called when people want to add or change Bruk's secrets from a secret picker (its *Manage
    /// Secrets…* button, shown only with this set).
    pub fn on_manage_secrets(mut self, f: impl Fn() + 'static) -> Self {
        self.on_manage_secrets = Some(Rc::new(f));
        self
    }

    /// Values that weren't saved, shown under their fields.
    pub fn problems(mut self, problems: Vec<FieldProblem>) -> Self {
        self.problems = problems;
        self
    }

    /// Hints shown under their fields, by field id, unless the field has a problem: what sessions
    /// use in place of a saved value the field no longer offers, say.
    pub fn hints(mut self, hints: BTreeMap<String, String>) -> Self {
        self.hints = hints;
        self
    }

    /// The action button whose call hasn't finished.
    pub fn action_running(mut self, action: Option<String>) -> Self {
        self.action_running = action;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called with a field's id and its new value, or `None` to clear it back to its default.
    pub fn on_change(mut self, f: impl Fn(&str, Option<Value>) + 'static) -> Self {
        self.on_change = Rc::new(f);
        self
    }

    /// Called with an action button's id once it is pressed (and confirmed, when destructive).
    pub fn on_action(mut self, f: impl Fn(&str) + 'static) -> Self {
        self.on_action = Rc::new(f);
        self
    }

    /// The page: one card per section that has something to show.
    pub fn render(self) -> AnyElement {
        let form = Rc::new(self);
        let resolved = form.schema.resolve(&form.values);
        let mut page = view().gap(px(14.0));
        for section in &form.schema.sections {
            let visible: Vec<&SettingsItem> = section
                .items
                .iter()
                .filter(|item| SettingsSchema::is_visible(item, &resolved))
                .collect();
            if visible.is_empty() {
                continue;
            }
            page = page.child(form.section(section, &visible, &resolved));
        }
        page.into_element()
    }

    fn id(&self, rest: &str) -> String {
        format!("{}-{rest}", self.prefix)
    }

    /// Where the form puts its fields' controls, a switch aside.
    fn control_place(&self) -> ControlPlace {
        if self.stacked {
            ControlPlace::Under
        } else {
            ControlPlace::Beside
        }
    }

    fn key(&self, field: &str) -> String {
        format!("{}/{field}", self.prefix)
    }

    fn section(
        self: &Rc<Self>,
        section: &SettingsSection,
        items: &[&SettingsItem],
        resolved: &SettingsMap,
    ) -> View {
        let mut card = card(&section.title).test_id(&self.id(&format!("section-{}", section.id)));
        if let Some(description) = &section.description {
            card = card.child(
                view().px(px(16.0)).pb(px(10.0)).mt(px(-4.0)).child(
                    text(description.clone())
                        .text_size(px(11.5))
                        .text_color(palette::text_muted()),
                ),
            );
        }
        for item in items {
            card = card.child(card_divider()).child(match item {
                SettingsItem::Field(field) => self.field(field, resolved.get(&field.id)),
                SettingsItem::InfoRow(row) => self.info_row(row),
                SettingsItem::Notice(notice) => view()
                    .px(px(12.0))
                    .py(px(10.0))
                    .child(notice_banner(
                        notice,
                        &self.id(&format!("notice-{}", notice.id)),
                    ))
                    .into_element(),
                SettingsItem::Action(action) => self.action(action),
                _ => view().into_element(),
            });
        }
        card
    }

    /// A read-only row: its label in a column [`INFO_LABEL_WIDTH`] wide where the row has room,
    /// which gives up room in a narrow form so the value keeps some, and its value beside it,
    /// wrapping onto more lines when it's too long for the rest.
    fn info_row(&self, row: &InfoRow) -> AnyElement {
        let mut shown = label_value_row(row.label.clone(), text(row.value.clone()))
            .label_width(INFO_LABEL_WIDTH);
        match row.tone {
            Some(NoticeTone::Warning) => shown = shown.value_color(palette::warning_text()),
            Some(NoticeTone::Error) => shown = shown.value_color(palette::destructive_text()),
            _ => {}
        }
        if row.monospace {
            shown = shown.mono();
        }
        view()
            .test_id(&self.id(&format!("info-{}", row.id)))
            .px(px(16.0))
            .py(px(11.0))
            .child(shown)
            .into_element()
    }

    fn action(self: &Rc<Self>, action: &SettingAction) -> AnyElement {
        let id = action.id.clone();
        let busy = self.action_running.as_deref() == Some(action.id.as_str());
        let any_busy = self.action_running.is_some();
        let confirming = self.state.confirming;
        let key = self.key(&format!("action:{id}"));
        let label = if busy {
            format!("{}\u{2026}", action.label)
        } else {
            action.label.clone()
        };
        let on_action = self.on_action.clone();
        let destructive = action.destructive;
        let press_key = key.clone();
        let press_id = id.clone();
        let press = move || {
            if destructive {
                confirming.set(Some(press_key.clone()));
            } else {
                on_action(&press_id);
            }
        };
        let mut left = view().flex_1().min_w(px(0.0)).gap(px(2.0));
        if let Some(description) = &action.description {
            left = left.child(
                text(description.clone())
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }
        let confirm_key = key.clone();
        let confirm_id = id.clone();
        let on_confirm = self.on_action.clone();
        let confirm_label = action.label.clone();
        let confirm_test = self.id(&format!("action-{id}-confirm"));
        let confirm_row_test = self.id(&format!("action-{id}-confirmation"));
        view()
            .px(px(16.0))
            .py(px(10.0))
            .gap(px(8.0))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(left)
                    .child(
                        action_button(label, destructive, press)
                            .test_id(&self.id(&format!("action-{id}")))
                            .accessibility_label(action.label.clone())
                            .disabled(self.disabled || any_busy),
                    ),
            )
            // The question and the buttons go on to more lines when they don't fit beside each
            // other: the question wraps, and the buttons stay whole.
            .child(when(
                move || confirming.get().as_deref() == Some(confirm_key.as_str()),
                move || {
                    let on_confirm = on_confirm.clone();
                    let confirm_id = confirm_id.clone();
                    view()
                        .test_id(&confirm_row_test)
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            text(format!("{confirm_label}? This can't be undone."))
                                .shrink_and_wrap()
                                .text_size(px(12.0))
                                .text_color(palette::text_secondary()),
                        )
                        .child(secondary_button("Cancel".to_owned(), move || {
                            confirming.set(None)
                        }))
                        .child(
                            action_button(confirm_label.clone(), true, move || {
                                confirming.set(None);
                                on_confirm(&confirm_id);
                            })
                            .test_id(&confirm_test),
                        )
                },
            ))
            .into_element()
    }

    fn problem_for(&self, field: &Field) -> Option<String> {
        self.problems
            .iter()
            .find(|problem| problem.field == field.id)
            .map(|problem| format!("{} {}", field.label, problem.message))
    }

    /// What shows under the field: its problem, or else its hint.
    fn note_for(&self, field: &Field) -> Option<Note> {
        self.problem_for(field)
            .map(Note::Problem)
            .or_else(|| self.hints.get(&field.id).cloned().map(Note::Hint))
    }

    fn field(self: &Rc<Self>, field: &Field, value: Option<&Value>) -> AnyElement {
        let note = self.note_for(field);
        match &field.kind {
            FieldKind::Bool => self.bool_field(field, value, note),
            FieldKind::Choice {
                options,
                allow_custom,
            } => self.choice_field(field, options, *allow_custom, value, note),
            FieldKind::Text {
                multiline: true, ..
            }
            | FieldKind::StringList
            | FieldKind::Json { .. } => self.multiline_field(field, value, note),
            FieldKind::SecretPicker { placeholder } => {
                self.secret_field(field, placeholder.as_deref(), value, note)
            }
            _ => {
                let errors = self.state.errors;
                let error = local_error(errors, self.key(&field.id));
                let control = self.inline_text_control(field, value);
                field_row(field, control, error, note, self.control_place())
            }
        }
    }

    fn bool_field(&self, field: &Field, value: Option<&Value>, note: Option<Note>) -> AnyElement {
        let on = value.and_then(Value::as_bool).unwrap_or(false);
        let on_change = self.on_change.clone();
        let id = field.id.clone();
        let control = switch(field.label.clone(), on, move || {
            on_change(&id, Some(Value::Bool(!on)))
        })
        .test_id(&self.id(&field.id))
        .disabled(self.disabled);
        field_row(field, control, view(), note, ControlPlace::Beside)
    }

    fn choice_field(
        self: &Rc<Self>,
        field: &Field,
        options: &[SelectChoice],
        allow_custom: bool,
        value: Option<&Value>,
        note: Option<Note>,
    ) -> AnyElement {
        let current = value.and_then(Value::as_str).unwrap_or_default().to_owned();
        let chosen = options.iter().find(|option| option.value == current);
        let shown = match chosen {
            Some(option) => text(option.label.clone()).shrink_and_truncate(),
            None if current.is_empty() => text("Choose\u{2026}").shrink_and_truncate(),
            // A value typed in that isn't one of the choices, such as a model id or an inference
            // profile's ARN, often has no place to break and ends with what tells it apart: it's
            // cut in its middle, so its start and its end both show.
            None => text(current.clone()).shrink_and_truncate_middle(),
        };
        let open = self.state.open_choice;
        let key = self.key(&field.id);
        // Nothing to choose and nothing to type: the field's description says why.
        let nothing_to_choose = options.is_empty() && !allow_custom;
        let pop_up = button()
            .test_id(&self.id(&field.id))
            .accessibility_label(field.label.clone())
            .disabled(self.disabled || nothing_to_choose)
            .on_press(self.toggle_pop_up(key.clone()))
            // Shrinks to the room its row gives it, cutting its text, and its caret stays whole.
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .disabled_style(|s| s.opacity(0.5))
            .child(
                shown
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette::text_primary()),
            )
            .child(icons::caret_down(palette::text_muted()));

        let form = self.clone();
        let field_for_list = field.clone();
        let options = options.to_vec();
        let list_key = key.clone();
        view()
            .child(field_row(field, pop_up, view(), note, self.control_place()))
            .child(when(
                move || open.get().as_deref() == Some(list_key.as_str()),
                move || form.choice_list(&field_for_list, &options, allow_custom, &current),
            ))
            .into_element()
    }

    fn choice_list(
        self: &Rc<Self>,
        field: &Field,
        options: &[SelectChoice],
        allow_custom: bool,
        current: &str,
    ) -> AnyElement {
        let open = self.state.open_choice;
        let mut list = view()
            .mx(px(16.0))
            .mb(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
            .overflow_hidden()
            .child(self.option_rows(field, options.to_vec(), current));
        if allow_custom {
            let key = self.key(&format!("{}#custom", field.id));
            let drafts = self.state.drafts;
            let errors = self.state.errors;
            let is_custom = !current.is_empty() && !options.iter().any(|o| o.value == current);
            let initial = if is_custom {
                current.to_owned()
            } else {
                String::new()
            };
            let value_key = key.clone();
            let change_key = key.clone();
            let use_key = key.clone();
            let on_change = self.on_change.clone();
            let id = field.id.clone();
            let label = field.label.clone();
            let use_value = Rc::new(move || {
                let typed = drafts
                    .with_untracked(|d| d.get(&use_key).cloned())
                    .unwrap_or_default();
                let typed = typed.trim().to_owned();
                if typed.is_empty() {
                    errors.update(|e| {
                        e.insert(use_key.clone(), format!("Type a value for {label}."));
                    });
                    return;
                }
                drafts.update(|d| {
                    d.remove(&use_key);
                });
                errors.update(|e| {
                    e.remove(&use_key);
                });
                open.set(None);
                on_change(&id, Some(Value::String(typed)));
            });
            let submit = use_value.clone();
            let error_key = key.clone();
            list = list.child(card_divider()).child(
                view()
                    .px(px(12.0))
                    .py(px(8.0))
                    .gap(px(6.0))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                text_box(self.id(&format!("{}-custom", field.id)))
                                    .value(move || {
                                        drafts
                                            .with(|d| d.get(&value_key).cloned())
                                            .unwrap_or_else(|| initial.clone())
                                    })
                                    .on_change(move |text: &str| {
                                        drafts.update(|d| {
                                            d.insert(change_key.clone(), text.to_owned());
                                        })
                                    })
                                    .on_submit(move |_: &str| submit())
                                    .placeholder("Another value")
                                    .app_class("font-mono")
                                    .flex_1(),
                            )
                            .child(
                                secondary_button("Use".to_owned(), move || use_value())
                                    .test_id(&self.id(&format!("{}-custom-use", field.id))),
                            ),
                    )
                    .child(local_error(errors, error_key)),
            );
        }
        list.into_element()
    }

    /// What a pop-up's button does: opens the pop-up `key` with an empty filter, or closes it when
    /// it's open.
    fn toggle_pop_up(&self, key: String) -> impl Fn() + 'static {
        let open = self.state.open_choice;
        let filter = self.state.choice_filter;
        move || {
            if open.get().as_deref() == Some(key.as_str()) {
                open.set(None);
            } else {
                filter.set(String::new());
                open.set(Some(key.clone()));
            }
        }
    }

    /// A pop-up's choices under their groups' headings, a check beside `current`. With
    /// [`FILTER_FROM`] or more, a filter box above them narrows them as people type, and says so
    /// when none match.
    fn option_rows(
        self: &Rc<Self>,
        field: &Field,
        options: Vec<SelectChoice>,
        current: &str,
    ) -> AnyElement {
        if options.len() < FILTER_FROM {
            let all: Vec<&SelectChoice> = options.iter().collect();
            return view()
                .child(self.grouped_rows(field, &all, current))
                .into_element();
        }
        let filter = self.state.choice_filter;
        let form = self.clone();
        let field_for_rows = field.clone();
        let current = current.to_owned();
        let no_match_id = self.id(&format!("{}-no-match", field.id));
        view()
            .child(
                view().px(px(12.0)).pt(px(8.0)).pb(px(4.0)).child(
                    text_box(self.id(&format!("{}-filter", field.id)))
                        .value(move || filter.get())
                        .on_change(move |typed: &str| filter.set(typed.to_owned()))
                        .placeholder("Filter")
                        .auto_focus(true),
                ),
            )
            .child(dynamic(move || {
                let typed = filter.get();
                let shown = matching(&options, &typed);
                if shown.is_empty() {
                    return view()
                        .test_id(&no_match_id)
                        .px(px(12.0))
                        .py(px(9.0))
                        .child(
                            text(format!("Nothing matches \u{201c}{}\u{201d}.", typed.trim()))
                                .text_size(px(12.0))
                                .text_color(palette::text_muted()),
                        )
                        .into_element();
                }
                form.grouped_rows(&field_for_rows, &shown, &current)
            }))
            .into_element()
    }

    /// `options` under their groups' headings, a check beside `current`.
    fn grouped_rows(
        self: &Rc<Self>,
        field: &Field,
        options: &[&SelectChoice],
        current: &str,
    ) -> AnyElement {
        let mut rows = view();
        for (group, members) in grouped(options) {
            if let Some(group) = group {
                rows = rows.child(
                    view().px(px(12.0)).pt(px(8.0)).pb(px(4.0)).child(
                        text(group)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text_muted()),
                    ),
                );
            }
            for option in members {
                rows = rows.child(self.option_row(field, option, option.value == current));
            }
        }
        rows.into_element()
    }

    /// One option of a pop-up list: a check beside the chosen one, its label, its description at
    /// the right. Too long to sit side by side, the label and the description share the row and
    /// each wraps in its part.
    fn option_row(
        self: &Rc<Self>,
        field: &Field,
        option: &SelectChoice,
        selected: bool,
    ) -> nsh_base::ButtonElement {
        let open = self.state.open_choice;
        let on_change = self.on_change.clone();
        let id = field.id.clone();
        let value = option.value.clone();
        let mut row = button()
            .test_id(&self.id(&format!("{}-option-{}", field.id, option.value)))
            .accessibility_label(option.label.clone())
            .on_press(move || {
                open.set(None);
                on_change(&id, Some(Value::String(value.clone())));
            })
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(7.0))
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .child(view().w(px(14.0)).child(when(
                move || selected,
                || icons::check(palette::nav_active_bg()),
            )))
            .child(
                text(option.label.clone())
                    .shrink_and_wrap()
                    .text_size(px(12.5))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(palette::text_primary()),
            );
        if let Some(description) = &option.description {
            row = row.child(view().flex_1()).child(
                text(description.clone())
                    .shrink_and_wrap()
                    .text_right()
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }
        row
    }

    /// A pop-up of Bruk's secrets, by name. The field keeps the picked secret's reference; one
    /// that no longer names a secret (it was deleted) says so.
    fn secret_field(
        self: &Rc<Self>,
        field: &Field,
        placeholder: Option<&str>,
        value: Option<&Value>,
        note: Option<Note>,
    ) -> AnyElement {
        let current = value.and_then(Value::as_str).unwrap_or_default().to_owned();
        let picked = self
            .secret_choices
            .iter()
            .find(|choice| choice.value == current);
        let (shown, missing) = match picked {
            Some(choice) => (choice.label.clone(), false),
            None if current.is_empty() => (
                placeholder
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Choose a secret\u{2026}".to_owned()),
                false,
            ),
            None => ("Secret not found".to_owned(), true),
        };
        let gone = missing.then(|| {
            Note::Problem(format!(
                "The secret picked for {} isn\u{2019}t in Bruk any more. Pick another.",
                field.label
            ))
        });
        let note = match note {
            Some(Note::Problem(problem)) => Some(Note::Problem(problem)),
            hint => gone.or(hint),
        };
        let open = self.state.open_choice;
        let key = self.key(&field.id);
        let pop_up = button()
            .test_id(&self.id(&field.id))
            .accessibility_label(field.label.clone())
            .disabled(self.disabled)
            .on_press(self.toggle_pop_up(key.clone()))
            // Shrinks to the room its row gives it, cutting the secret's name, and its icons stay
            // whole.
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::control_bg())
            .hover(|s| s.bg(palette::subtle_surface_bg()))
            .active(|s| s.opacity(0.8))
            .disabled_style(|s| s.opacity(0.5))
            .child(icons::lock_permission(palette::text_muted()))
            .child(
                text(shown)
                    .shrink_and_truncate()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if missing {
                        palette::warning_text()
                    } else {
                        palette::text_primary()
                    }),
            )
            .child(icons::caret_down(palette::text_muted()));

        let form = self.clone();
        let field_for_list = field.clone();
        let list_key = key.clone();
        view()
            .child(field_row(field, pop_up, view(), note, self.control_place()))
            .child(when(
                move || open.get().as_deref() == Some(list_key.as_str()),
                move || form.secret_list(&field_for_list, &current),
            ))
            .into_element()
    }

    fn secret_list(self: &Rc<Self>, field: &Field, current: &str) -> AnyElement {
        let open = self.state.open_choice;
        let mut list = view()
            .mx(px(16.0))
            .mb(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(palette::border_color())
            .bg(palette::card_inset_bg())
            .overflow_hidden();
        if self.secret_choices.is_empty() {
            list = list.child(
                view().px(px(12.0)).py(px(9.0)).child(
                    text("Bruk has no secrets to pick yet. Add one in Settings \u{203a} Secrets.")
                        .text_size(px(12.0))
                        .text_color(palette::text_muted()),
                ),
            );
        }
        list = list.child(self.option_rows(field, self.secret_choices.clone(), current));
        if !current.is_empty() && !field.required {
            let on_change = self.on_change.clone();
            let id = field.id.clone();
            list = list.child(card_divider()).child(
                button()
                    .test_id(&self.id(&format!("{}-none", field.id)))
                    .accessibility_label("None")
                    .on_press(move || {
                        open.set(None);
                        on_change(&id, None);
                    })
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .hover(|s| s.bg(palette::subtle_surface_bg()))
                    .active(|s| s.opacity(0.8))
                    .child(view().w(px(14.0)))
                    .child(
                        text("None")
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    ),
            );
        }
        if let Some(manage) = self.on_manage_secrets.clone() {
            list = list.child(card_divider()).child(
                view().px(px(12.0)).py(px(8.0)).flex_row().child(
                    secondary_button("Manage Secrets\u{2026}".to_owned(), move || {
                        open.set(None);
                        manage();
                    })
                    .test_id(&self.id(&format!("{}-manage", field.id))),
                ),
            );
        }
        list.into_element()
    }

    /// A one-line text box, with Save while what's typed differs from what's saved (and Choose…
    /// for paths). The box is [`TEXT_BOX_WIDTH`] wide where there's room and shrinks where there
    /// isn't, and the buttons stay whole beside it.
    fn inline_text_control(self: &Rc<Self>, field: &Field, value: Option<&Value>) -> AnyElement {
        let saved = text_of(&field.kind, value);
        let key = self.key(&field.id);
        let drafts = self.state.drafts;
        let commit = self.committer(field);
        let submit = commit.clone();
        let save = commit.clone();
        let value_key = key.clone();
        let change_key = key.clone();
        let dirty_key = key.clone();
        let shown = saved.clone();
        let placeholder = match &field.kind {
            FieldKind::Text { placeholder, .. } => placeholder.clone().unwrap_or_default(),
            _ => field
                .default
                .as_ref()
                .map(|default| text_of(&field.kind, Some(default)))
                .unwrap_or_default(),
        };
        let mut box_ = text_box(self.id(&field.id))
            .value(move || {
                drafts
                    .with(|d| d.get(&value_key).cloned())
                    .unwrap_or_else(|| shown.clone())
            })
            .on_change(move |text: &str| {
                drafts.update(|d| {
                    d.insert(change_key.clone(), text.to_owned());
                })
            })
            .on_submit(move |_: &str| submit())
            .placeholder(placeholder)
            .w(px(TEXT_BOX_WIDTH))
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .disabled(self.disabled);
        if matches!(
            field.kind,
            FieldKind::Path { .. } | FieldKind::Integer { .. } | FieldKind::Number { .. }
        ) {
            box_ = box_.app_class("font-mono");
        }
        let mut row = view()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(box_)
            .child(when(
                move || drafts.with(|d| d.get(&dirty_key).is_some_and(|draft| *draft != saved)),
                {
                    let test_id = self.id(&format!("{}-save", field.id));
                    move || {
                        let save = save.clone();
                        secondary_button("Save".to_owned(), move || save()).test_id(&test_id)
                    }
                },
            ));
        if let FieldKind::Path { pick_directory } = field.kind {
            let on_change = self.on_change.clone();
            let id = field.id.clone();
            let title = field.label.clone();
            row = row.child(
                secondary_button("Choose\u{2026}".to_owned(), move || {
                    let dialog = if pick_directory {
                        OpenDialog::folders()
                    } else {
                        OpenDialog::files()
                    };
                    let answer = pick_paths(dialog.title(title.clone()).button_label("Choose"));
                    let on_change = on_change.clone();
                    let id = id.clone();
                    Owner::detached().run(|| {
                        spawn(async move {
                            if let Ok(Some(paths)) = answer.await
                                && let Some(path) = paths.into_iter().next()
                            {
                                on_change(&id, Some(Value::String(path.display().to_string())));
                            }
                        });
                    });
                })
                .test_id(&self.id(&format!("{}-choose", field.id)))
                .disabled(self.disabled),
            );
        }
        row.into_element()
    }

    /// A text box under the label, for long text, lists (one per line) and JSON.
    fn multiline_field(
        self: &Rc<Self>,
        field: &Field,
        value: Option<&Value>,
        note: Option<Note>,
    ) -> AnyElement {
        let saved = text_of(&field.kind, value);
        let key = self.key(&field.id);
        let drafts = self.state.drafts;
        let errors = self.state.errors;
        let save = self.committer(field);
        let value_key = key.clone();
        let change_key = key.clone();
        let dirty_key = key.clone();
        let shown = saved.clone();
        let hint = match field.kind {
            FieldKind::StringList => Some("One per line."),
            FieldKind::Json { .. } => Some("JSON."),
            _ => None,
        };
        let test_id = self.id(&format!("{}-save", field.id));
        let mut box_ = text_box(self.id(&field.id))
            .multiline(true)
            .value(move || {
                drafts
                    .with(|d| d.get(&value_key).cloned())
                    .unwrap_or_else(|| shown.clone())
            })
            .on_change(move |text: &str| {
                drafts.update(|d| {
                    d.insert(change_key.clone(), text.to_owned());
                })
            })
            .min_h(px(64.0))
            .disabled(self.disabled);
        if !matches!(field.kind, FieldKind::Text { .. }) {
            box_ = box_.app_class("font-mono");
        }
        let mut head = view().gap(px(2.0)).child(
            text(field.label.clone())
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        );
        let description = match (&field.description, hint) {
            (Some(description), Some(hint)) => Some(format!("{description} {hint}")),
            (Some(description), None) => Some(description.clone()),
            (None, hint) => hint.map(str::to_owned),
        };
        if let Some(description) = description {
            head = head.child(
                text(description)
                    .text_size(px(11.5))
                    .text_color(palette::text_muted()),
            );
        }
        view()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(8.0))
            .child(head)
            .child(box_)
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(view().flex_1().child(local_error(errors, key)))
                    .child(when(
                        move || {
                            drafts.with(|d| d.get(&dirty_key).is_some_and(|draft| *draft != saved))
                        },
                        move || {
                            let save = save.clone();
                            secondary_button("Save".to_owned(), move || save()).test_id(&test_id)
                        },
                    )),
            )
            .child(note_text(note))
            .into_element()
    }

    /// Saves what was typed into `field`, once it parses and fits the field.
    fn committer(&self, field: &Field) -> Rc<dyn Fn()> {
        let key = self.key(&field.id);
        let drafts = self.state.drafts;
        let errors = self.state.errors;
        let on_change = self.on_change.clone();
        let field = field.clone();
        Rc::new(move || {
            let Some(typed) = drafts.with_untracked(|d| d.get(&key).cloned()) else {
                return;
            };
            match parse_text(&field.kind, &typed) {
                Ok(value) => {
                    if let Some(value) = &value
                        && let Err(message) = field.kind.check(value)
                    {
                        let message = format!("{} {message}", field.label);
                        errors.update(|e| {
                            e.insert(key.clone(), message);
                        });
                        return;
                    }
                    drafts.update(|d| {
                        d.remove(&key);
                    });
                    errors.update(|e| {
                        e.remove(&key);
                    });
                    on_change(&field.id, value);
                }
                Err(message) => {
                    let message = format!("{} {message}", field.label);
                    errors.update(|e| {
                        e.insert(key.clone(), message);
                    });
                }
            }
        })
    }
}

/// The options with `typed` in their label, value, description or group, ignoring case and the
/// spaces around it; all of them while nothing is typed.
fn matching<'a>(options: &'a [SelectChoice], typed: &str) -> Vec<&'a SelectChoice> {
    let typed = typed.trim().to_lowercase();
    options
        .iter()
        .filter(|option| {
            typed.is_empty()
                || [
                    Some(&option.label),
                    Some(&option.value),
                    option.description.as_ref(),
                    option.group.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|text| text.to_lowercase().contains(&typed))
        })
        .collect()
}

/// `options` by group, in the order each group first appears, ungrouped options first.
fn grouped<'a>(options: &[&'a SelectChoice]) -> Vec<(Option<String>, Vec<&'a SelectChoice>)> {
    let mut groups: Vec<(Option<String>, Vec<&SelectChoice>)> = Vec::new();
    let ungrouped: Vec<&SelectChoice> = options
        .iter()
        .copied()
        .filter(|o| o.group.is_none())
        .collect();
    if !ungrouped.is_empty() {
        groups.push((None, ungrouped));
    }
    for option in options.iter().copied().filter(|o| o.group.is_some()) {
        match groups.iter_mut().find(|(group, _)| *group == option.group) {
            Some((_, members)) => members.push(option),
            None => groups.push((option.group.clone(), vec![option])),
        }
    }
    groups
}

/// How a value is shown in a text box.
fn text_of(kind: &FieldKind, value: Option<&Value>) -> String {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return String::new();
    };
    match kind {
        FieldKind::StringList => value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map_or_else(|| item.to_string(), str::to_owned)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        FieldKind::Json { .. } => serde_json::to_string_pretty(value).unwrap_or_default(),
        _ => value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    }
}

/// What text typed into a field means: `None` (back to the default) when it's empty, otherwise
/// the value, or why it isn't one. The message reads after the field's label.
fn parse_text(kind: &FieldKind, typed: &str) -> Result<Option<Value>, String> {
    let trimmed = typed.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value = match kind {
        FieldKind::Integer { .. } => Value::from(
            trimmed
                .parse::<i64>()
                .map_err(|_| "has to be a whole number".to_owned())?,
        ),
        FieldKind::Number { .. } => {
            let number = trimmed
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .ok_or_else(|| "has to be a number".to_owned())?;
            Value::Number(number)
        }
        FieldKind::StringList => Value::Array(
            typed
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(|line| Value::String(line.to_owned()))
                .collect(),
        ),
        FieldKind::Json { .. } => {
            serde_json::from_str(trimmed).map_err(|err| format!("isn't valid JSON ({err})"))?
        }
        FieldKind::Text {
            multiline: true, ..
        } => Value::String(typed.to_owned()),
        _ => Value::String(trimmed.to_owned()),
    };
    Ok(Some(value))
}

// --- Building blocks, shared with the pages that hold a form --------------------------------

/// A titled card, like the other Preferences cards.
pub fn card(title: &str) -> View {
    view()
        .rounded(px(10.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_bg())
        .overflow_hidden()
        .child(
            view().px(px(16.0)).py(px(10.0)).child(
                text(title.to_owned())
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette::text_secondary()),
            ),
        )
}

pub fn card_divider() -> impl IntoElement {
    view().h(px(1.0)).w_full().bg(palette::divider_color())
}

/// The muted label of a read-only row.
pub fn row_label(label: &str) -> impl IntoElement {
    view().w(px(148.0)).flex_shrink_0().child(
        text(label.to_owned())
            .text_size(px(13.0))
            .text_color(palette::text_muted()),
    )
}

/// A read-only row: a label and a value.
pub fn value_row(label: &str, value: String, monospace: bool) -> View {
    let mut shown = text(value)
        .text_size(px(12.5))
        .text_color(palette::text_primary());
    if monospace {
        shown = shown.app_class("font-mono");
    }
    view()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(11.0))
        .child(row_label(label))
        .child(view().flex_1().min_w(px(0.0)).child(shown))
}

/// What shows under a field: what's wrong with its value, or a hint about it.
enum Note {
    Problem(String),
    Hint(String),
}

/// A field's label and description, its control, and underneath what's wrong with what was typed
/// (`error`), what's wrong with its saved value, or a hint.
///
/// Beside the label ([`ControlPlace::Beside`]), the control sits at the right and keeps its width
/// up to [`CONTROL_MAX_SHARE`] of the row, shrinking past it, and the label and description take
/// the rest and wrap there; `error` is at the right under the control, wrapping across the row
/// rather than widening the control. Under the label ([`ControlPlace::Under`]), the control keeps
/// its width up to the row's, shrinking past it.
fn field_row(
    field: &Field,
    control: impl IntoElement,
    error: impl IntoElement,
    note: Option<Note>,
    place: ControlPlace,
) -> AnyElement {
    let mut left = view().gap(px(2.0)).child(
        text(field.label.clone())
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::text_primary()),
    );
    if let Some(description) = &field.description {
        left = left.child(
            text(description.clone())
                .text_size(px(11.5))
                .text_color(palette::text_muted()),
        );
    }
    let row = view().px(px(16.0)).py(px(12.0)).gap(px(6.0));
    let (row, error) = match place {
        ControlPlace::Beside => (
            row.child(
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(left.flex_1().min_w(px(0.0)))
                    .child(
                        view()
                            .flex_shrink(1.0)
                            .min_w(px(0.0))
                            .max_w(relative(CONTROL_MAX_SHARE))
                            .flex_row()
                            .justify_end()
                            .child(control),
                    ),
            ),
            view().items_end().child(error),
        ),
        ControlPlace::Under => (
            row.child(left).child(view().flex_row().child(control)),
            view().child(error),
        ),
    };
    // The error and the note are one child, so a field with neither is as tall as it was.
    row.child(view().child(error).child(note_text(note)))
        .into_element()
}

fn note_text(note: Option<Note>) -> AnyElement {
    match note {
        Some(Note::Problem(problem)) => text(problem)
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette::destructive_text())
            .into_element(),
        Some(Note::Hint(hint)) => text(hint)
            .text_size(px(12.0))
            .text_color(palette::warning_text())
            .into_element(),
        None => view().into_element(),
    }
}

fn local_error(errors: Signal<BTreeMap<String, String>>, key: String) -> impl IntoElement {
    let shown_key = key.clone();
    when(
        move || errors.with(|e| e.contains_key(&key)),
        move || {
            let key = shown_key.clone();
            text(move || errors.with(|e| e.get(&key).cloned()).unwrap_or_default())
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text())
        },
    )
}

fn text_box(test_id: String) -> nsh_core::element::Input {
    input()
        .test_id(&test_id)
        .px(px(9.0))
        .py(px(6.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::card_inset_bg())
        .rounded(px(7.0))
        .text_color(palette::text_primary())
}

/// A macOS-style switch, labelled for VoiceOver and UI tests.
pub fn switch(label: String, on: bool, on_toggle: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .accessibility_label(label)
        .on_press(on_toggle)
        .w(px(38.0))
        .h(px(22.0))
        .p(px(2.0))
        .rounded_full()
        .flex_row()
        .items_center()
        .justify_start()
        .bg(if on {
            palette::nav_active_bg()
        } else {
            palette::switch_off_bg()
        })
        .active(|s| s.opacity(0.85))
        .disabled_style(|s| s.opacity(0.5))
        .child(
            view()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .bg(palette::nav_active_fg())
                .ml(if on { px(16.0) } else { px(0.0) }),
        )
}

pub fn secondary_button(label: String, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .on_press(on_press)
        .px(px(12.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::border_color())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.5))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_primary()),
        )
}

pub fn primary_button(label: String, on_press: impl Fn() + 'static) -> nsh_base::ButtonElement {
    button()
        .on_press(on_press)
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(palette::nav_active_bg())
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.5))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette::nav_active_fg()),
        )
}

/// A button for a settings action; destructive ones are drawn in red.
pub fn action_button(
    label: String,
    destructive: bool,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    if !destructive {
        return secondary_button(label, on_press);
    }
    button()
        .on_press(on_press)
        .px(px(12.0))
        .py(px(5.5))
        .rounded(px(7.0))
        .border_1()
        .border_color(palette::destructive_text())
        .bg(palette::control_bg())
        .hover(|s| s.bg(palette::subtle_surface_bg()))
        .active(|s| s.opacity(0.8))
        .disabled_style(|s| s.opacity(0.5))
        .child(
            text(label)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text()),
        )
}

/// A callout: a module's caveat, warning or error, with its link.
pub fn notice_banner(notice: &Notice, test_id: &str) -> impl IntoElement {
    let (accent, icon) = match notice.tone {
        NoticeTone::Warning => (
            palette::warning_icon(),
            icons::alert_circle(palette::warning_icon()).into_element(),
        ),
        NoticeTone::Error => (
            palette::destructive_text(),
            icons::alert_circle(palette::destructive_text()).into_element(),
        ),
        _ => (
            palette::border_color(),
            icons::info_circle(palette::text_secondary()).into_element(),
        ),
    };
    let mut body = view().flex_1().min_w(px(0.0)).gap(px(3.0)).child(
        text(notice.title.clone())
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette::text_primary()),
    );
    if !notice.body.is_empty() {
        body = body.child(
            text(notice.body.clone())
                .text_size(px(12.0))
                .text_color(palette::text_secondary()),
        );
    }
    if let Some(link) = &notice.link {
        let url = link.url.clone();
        body = body.child(
            button()
                .accessibility_label(link.label.clone())
                .on_press(move || {
                    if url.starts_with("https://") || url.starts_with("http://") {
                        drop(nsh_core::element::open_url(url.clone()));
                    }
                })
                .flex_row()
                .items_center()
                .gap(px(4.0))
                // A long link wraps, and its icon stays whole after it.
                .child(
                    text(link.label.clone())
                        .shrink_and_wrap()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette::link_blue()),
                )
                .child(icons::external_link(palette::link_blue())),
        );
    }
    view()
        .test_id(test_id)
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .p(px(12.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(accent)
        .bg(palette::card_inset_bg())
        .child(icon)
        .child(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(options: &[&SelectChoice]) -> Vec<String> {
        options.iter().map(|option| option.value.clone()).collect()
    }

    #[test]
    fn a_filter_matches_the_label_value_description_or_group_ignoring_case() {
        let options = [
            SelectChoice::new("acme.MKT", "Marketing"),
            SelectChoice::new("acme.OPS", "Operations").with_description("On call"),
            SelectChoice::new("sonnet", "Sonnet").with_group("Older models"),
            SelectChoice::new("opus", "Opus"),
        ];
        for (typed, expected) in [
            ("", vec!["acme.MKT", "acme.OPS", "sonnet", "opus"]),
            ("   ", vec!["acme.MKT", "acme.OPS", "sonnet", "opus"]),
            // The label, whatever its case, and with spaces around what's typed.
            ("market", vec!["acme.MKT"]),
            (" OPUS ", vec!["opus"]),
            // The value.
            ("acme.", vec!["acme.MKT", "acme.OPS"]),
            ("mkt", vec!["acme.MKT"]),
            // The description and the group.
            ("on call", vec!["acme.OPS"]),
            ("older", vec!["sonnet"]),
            // Text inside a word, in any of them.
            ("on", vec!["acme.OPS", "sonnet"]),
            ("nothing like it", vec![]),
        ] {
            assert_eq!(values(&matching(&options, typed)), expected, "{typed:?}");
        }
    }

    #[test]
    fn grouped_lists_ungrouped_options_first_then_each_group_where_it_first_comes() {
        let options = [
            SelectChoice::new("a", "A").with_group("Later"),
            SelectChoice::new("b", "B"),
            SelectChoice::new("c", "C").with_group("Earlier"),
            SelectChoice::new("d", "D").with_group("Later"),
        ];
        let all: Vec<&SelectChoice> = options.iter().collect();
        let groups: Vec<(Option<String>, Vec<String>)> = grouped(&all)
            .into_iter()
            .map(|(group, members)| (group, values(&members)))
            .collect();
        assert_eq!(
            groups,
            vec![
                (None, vec!["b".to_owned()]),
                (
                    Some("Later".to_owned()),
                    vec!["a".to_owned(), "d".to_owned()]
                ),
                (Some("Earlier".to_owned()), vec!["c".to_owned()]),
            ]
        );
    }
}
