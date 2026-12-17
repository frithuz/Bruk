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
//! combobox, numeric input or text box), `<prefix>-<field>-save` saves typed text,
//! `<prefix>-<field>-option-<value>` is a choice (for a secret picker, the value is the secret's
//! reference), and typing in the control narrows the choices.
//! `<prefix>-<field>-repick` confirms a saved secret reference for this module,
//! `<prefix>-<field>-no-match` what it says when none match, `<prefix>-<field>-none` clears a
//! secret picker, `<prefix>-<field>-manage` opens Bruk's secrets, `<prefix>-action-<id>` a
//! button, `<prefix>-notice-<id>` a callout, `<prefix>-info-<id>` a read-only row and
//! `<prefix>-section-<id>` a section.
//!
//! Typing in a combobox narrows its pop-up to
//! the choices with the text in their label, value, description or group, ignoring case. It is
//! empty each time the pop-up opens.
//!
//! A secret picker lists the secrets the caller passes to [`SettingsForm::secret_choices`] (their
//! names only: the form never sees a secret's value), and keeps the reference of the one picked.

use std::{collections::BTreeMap, rc::Rc};

use crate::controls::{button, combobox, input, number_input};
use factory_module_api::secret::SecretString;
use factory_module_api::settings::{
    Field, FieldKind, FieldProblem, InfoRow, Notice, NoticeTone, SelectChoice, SettingAction,
    SettingsItem, SettingsMap, SettingsSchema, SettingsSection,
};
use factory_store::SettingChange;
use factory_ui_kit::{
    icons,
    long_text::{TextInRow, label_value_row},
    palette,
};
use nsh_base::{SelectEntry, SelectItem};
use nsh_core::{file_dialog::OpenDialog, prelude::*};
use serde_json::Value;

/// A settings form keeps drafts and errors between redraws. Create it once
/// outside anything drawn again.
#[derive(Clone, Copy)]
pub struct SettingsFormState {
    drafts: Signal<BTreeMap<String, String>>,
    errors: Signal<BTreeMap<String, String>>,
}

impl SettingsFormState {
    /// Clear drafts and open controls before showing another connection's fields.
    pub fn reset(self) {
        self.drafts.set(BTreeMap::new());
        self.errors.set(BTreeMap::new());
    }

    pub fn new() -> Self {
        Self {
            drafts: signal(BTreeMap::new()),
            errors: signal(BTreeMap::new()),
        }
    }
}

impl Default for SettingsFormState {
    fn default() -> Self {
        Self::new()
    }
}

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

type OnChange = Rc<dyn Fn(&str, SettingChange)>;
type OnAction = Rc<dyn Fn(&str)>;
type OnPrivateAction = Rc<dyn Fn(&str, SecretString)>;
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
    on_private_action: Option<OnPrivateAction>,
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
            on_private_action: None,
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

    /// Called with the edited field and whether the change came from a secret picker.
    pub fn on_change(mut self, f: impl Fn(&str, SettingChange) + 'static) -> Self {
        self.on_change = Rc::new(f);
        self
    }

    /// Called with an action button's id once it is pressed (and confirmed, when destructive).
    pub fn on_action(mut self, f: impl Fn(&str) + 'static) -> Self {
        self.on_action = Rc::new(f);
        self
    }

    /// Only module settings panes accept a private action. Its draft
    /// belongs to the mounted button and is never an ordinary field.
    pub fn on_private_action(mut self, run: impl Fn(&str, SecretString) + 'static) -> Self {
        self.on_private_action = Some(Rc::new(run));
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
        let label = if busy {
            format!("{}\u{2026}", action.label)
        } else {
            action.label.clone()
        };
        let mut row = view().px(px(16.0)).py(px(10.0)).gap(px(8.0));
        let private = if let Some(prompt) = &action.private_input {
            let Some(run) = self.on_private_action.clone() else {
                return view().into_element();
            };
            // A new account, connection, action or pane draws a fresh row.
            // Bind the input directly so each keystroke updates only this control.
            let draft = signal(SecretString::default());
            if !self.disabled && !any_busy {
                row = row
                    .child(
                        text(prompt.clone())
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    )
                    .child(
                        input(prompt.clone())
                            .masked(true)
                            .test_id(&self.id(&format!("action-{id}-input")))
                            .value(move || draft.get().into_inner())
                            .on_change(move |value: &str| draft.set(SecretString::new(value)))
                            .px(px(9.0))
                            .py(px(6.0))
                            .border_1()
                            .border_color(palette::field_border())
                            .bg(palette::card_inset_bg())
                            .rounded(px(7.0)),
                    )
                    .child(
                        secondary_button("Cancel".into(), move || {
                            draft.set(SecretString::default())
                        })
                        .test_id(&self.id(&format!("action-{id}-cancel"))),
                    );
            }
            Some((run, draft))
        } else {
            None
        };
        let ordinary = self.on_action.clone();
        let destructive = action.destructive;
        let press_id = id.clone();
        let confirm_label = action.label.clone();
        let press = move || {
            // Take the value before showing any confirmation. Cancelling the
            // prompt drops the submission, leaving the masked field blank.
            let id = press_id.clone();
            let run: Box<dyn FnOnce()> = if let Some((submit, draft)) = &private {
                let value = draft.get_untracked();
                draft.set(SecretString::default());
                if value.is_empty() {
                    return;
                }
                let submit = submit.clone();
                Box::new(move || submit(&id, value))
            } else {
                let submit = ordinary.clone();
                Box::new(move || submit(&id))
            };
            if destructive {
                crate::confirmation::confirm_destructive(
                    format!("{confirm_label}?"),
                    "This can't be undone.",
                    confirm_label.clone(),
                    run,
                );
            } else {
                run();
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
        row.child(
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
            FieldKind::SecretPicker { .. } => {
                self.choice_field(field, &self.secret_choices, false, value, note)
            }
            _ => {
                let errors = self.state.errors;
                let error = local_error(errors, self.key(&field.id));
                let details = element_ref();
                let control = self.inline_text_control(field, value, details);
                field_row(field, control, error, note, self.control_place(), details)
            }
        }
    }

    fn bool_field(&self, field: &Field, value: Option<&Value>, note: Option<Note>) -> AnyElement {
        let on = value.and_then(Value::as_bool).unwrap_or(false);
        let on_change = self.on_change.clone();
        let id = field.id.clone();
        let control = switch(field.label.clone(), on, move || {
            on_change(&id, SettingChange::Value(Some(Value::Bool(!on))))
        })
        .test_id(&self.id(&field.id))
        .disabled(self.disabled);
        field_row(
            field,
            control,
            view(),
            note,
            ControlPlace::Beside,
            element_ref(),
        )
    }

    fn choice_field(
        self: &Rc<Self>,
        field: &Field,
        options: &[SelectChoice],
        allow_custom: bool,
        value: Option<&Value>,
        mut note: Option<Note>,
    ) -> AnyElement {
        let current = value.and_then(Value::as_str).unwrap_or_default();
        let missing = !current.is_empty() && !options.iter().any(|o| o.value == current);
        let secret = matches!(field.kind, FieldKind::SecretPicker { .. });
        let placeholder = match &field.kind {
            FieldKind::SecretPicker { placeholder } => {
                placeholder.as_deref().unwrap_or("Choose a secret…")
            }
            _ => "Choose…",
        };
        if secret && missing && !matches!(note, Some(Note::Problem(_))) {
            note = Some(Note::Problem(format!(
                "The secret picked for {} isn’t in Bruk any more. Pick another.",
                field.label
            )));
        }

        let id = self.id(&field.id);
        let option_id = id.clone();
        let selected = (!current.is_empty()).then(|| SharedString::from(current.to_owned()));
        let options = Rc::new(options.to_vec());
        let entries = options.clone();
        let custom = missing.then(|| {
            let label = if secret { "Secret not found" } else { current };
            SelectItem::new(current.to_owned(), label.to_owned()).disabled(true)
        });
        let query = signal(SharedString::default());
        let on_change = self.on_change.clone();
        let field_id = field.id.clone();
        let clear = secret && !field.required && selected.is_some();
        let no_secrets = secret && options.is_empty();
        let selected_value = selected.clone();
        let details = element_ref();
        let mut picker = combobox(field.label.clone())
            .accessibility_described_by(details)
            .input_test_id(id.clone())
            .w(px(260.0))
            .flex_shrink(1.0)
            .placeholder(placeholder.to_owned())
            .disabled(self.disabled || (!secret && options.is_empty() && !allow_custom))
            .value(move || Some(selected_value.clone().into_iter().collect::<Vec<_>>()))
            .items(move || {
                let query = query.get();
                let mut items = choice_items(&entries, &query, secret);
                if query.is_empty() {
                    items.extend(custom.clone());
                }
                // NSH's clear icon is pointer-only. A searchable list option
                // lets someone using the keyboard clear an optional secret.
                if clear {
                    items.push(SelectItem::new("", "None"));
                }
                items
            })
            .query(move || Some(query.get()))
            .on_query_change(move |typed: &SharedString| {
                let next = crate::controls::picker_query(&query.get_untracked(), typed);
                query.set(next.to_owned().into());
            })
            .on_close(move || query.set(SharedString::default()))
            .on_change(move |values: &Vec<SharedString>| {
                if let Some(value) = values.first() {
                    let value = if secret {
                        SettingChange::Pick(
                            (!clear || !value.is_empty()).then(|| value.to_string()),
                        )
                    } else {
                        SettingChange::Value(Some(Value::String(value.to_string())))
                    };
                    on_change(&field_id, value);
                }
            })
            .render_item(move |entry: &SelectEntry| {
                let mut row = view().flex_row().items_center().gap(px(8.0));
                if let Some(option) = options.iter().find(|o| o.value == entry.value.as_str()) {
                    row = row.test_id(&format!("{option_id}-option-{}", option.value));
                    let chosen = selected.as_ref() == Some(&entry.value);
                    if chosen {
                        row = row.child(icons::check(palette::nav_active_bg()));
                    }
                    row = row.child(
                        text(option.label.clone())
                            .shrink_and_wrap()
                            .text_size(px(12.5))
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
                } else {
                    if entry.value.is_empty() {
                        row = row.test_id(&format!("{option_id}-none"));
                    }
                    row.child(
                        text(entry.title.clone())
                            .shrink_and_truncate_middle()
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    )
                }
            })
            .empty(
                view().test_id(&format!("{id}-no-match")).p(px(8.0)).child(
                    text(move || {
                        if no_secrets {
                            "Bruk has no secrets to pick yet. Add one in Settings › Secrets."
                                .to_owned()
                        } else {
                            format!("Nothing matches “{}”.", query.get().trim())
                        }
                    })
                    .text_size(px(12.0))
                    .text_color(palette::text_muted()),
                ),
            );
        if secret {
            picker = picker.prefix(icons::lock_permission(palette::text_muted()));
        }
        // An action inside the list would disappear when Tab leaves the input.
        let mut row = view().child(field_row(
            field,
            picker,
            view(),
            note,
            self.control_place(),
            details,
        ));
        // A saved reference alone does not establish permission. Offer an explicit
        // re-pick even when the combobox suppresses selecting the same item again.
        if secret && !missing && !current.is_empty() {
            let change = self.on_change.clone();
            let field_id = field.id.clone();
            let reference = current.to_owned();
            row = row.child(
                view().items_end().px(px(16.0)).pb(px(8.0)).child(
                    secondary_button("Choose this secret again".to_owned(), move || {
                        change(&field_id, SettingChange::Pick(Some(reference.clone())))
                    })
                    .disabled(self.disabled)
                    .test_id(&format!("{id}-repick")),
                ),
            );
        }
        if secret && let Some(manage) = self.on_manage_secrets.clone() {
            row = row.child(
                view().items_end().px(px(16.0)).pb(px(8.0)).child(
                    secondary_button("Manage Secrets…".to_owned(), move || manage())
                        .disabled(self.disabled)
                        .test_id(&format!("{id}-manage")),
                ),
            );
        }
        if allow_custom {
            row = row.child(self.custom_choice(field, if missing { current } else { "" }));
        }
        row.into_element()
    }

    fn custom_choice(&self, field: &Field, current: &str) -> AnyElement {
        let key = self.key(&format!("{}#custom", field.id));
        let drafts = self.state.drafts;
        let errors = self.state.errors;
        let initial = current.to_owned();
        let saved = initial.clone();
        let value_key = key.clone();
        let change_key = key.clone();
        let use_key = key.clone();
        let on_change = self.on_change.clone();
        let id = field.id.clone();
        let label = field.label.clone();
        let use_value = Rc::new(move || {
            let typed = drafts
                .with_untracked(|d| d.get(&use_key).cloned())
                .unwrap_or_else(|| saved.clone());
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
            on_change(&id, SettingChange::Value(Some(Value::String(typed))));
        });
        let submit = use_value.clone();
        let error_key = key.clone();
        view()
            .child(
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
                                text_box(
                                    self.id(&format!("{}-custom", field.id)),
                                    format!("Custom {}", field.label),
                                )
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
                                .disabled(self.disabled)
                                .placeholder("Another value")
                                .app_class("font-mono")
                                .flex_1(),
                            )
                            .child(
                                secondary_button("Use".to_owned(), move || use_value())
                                    .disabled(self.disabled)
                                    .test_id(&self.id(&format!("{}-custom-use", field.id))),
                            ),
                    )
                    .child(local_error(errors, error_key)),
            )
            .into_element()
    }

    /// A one-line text box, with Save while what's typed differs from what's saved (and Choose…
    /// for paths). The box is [`TEXT_BOX_WIDTH`] wide where there's room and shrinks where there
    /// isn't, and the buttons stay whole beside it.
    fn inline_text_control(
        self: &Rc<Self>,
        field: &Field,
        value: Option<&Value>,
        details: ElementRef,
    ) -> AnyElement {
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
        let read = move || {
            drafts
                .with(|d| d.get(&value_key).cloned())
                .unwrap_or_else(|| shown.clone())
        };
        let change = move |next| {
            drafts.update(|d| {
                d.insert(change_key.clone(), next);
            })
        };
        let bounds = match field.kind {
            FieldKind::Integer { min, max } => Some((min.map(|n| n as f64), max.map(|n| n as f64))),
            FieldKind::Number { min, max } => Some((min, max)),
            _ => None,
        };
        let box_ = if let Some((min, max)) = bounds {
            let number = computed(move || read().parse::<f64>().ok());
            number_input(field.label.clone())
                .accessibility_described_by(details)
                .test_id(&self.id(&field.id))
                .value(move || number.get())
                // Steps stop at the schema bounds. Keep an out-of-range typed
                // draft until Save can explain the problem instead of silently
                // changing it to a different, valid number on blur or Enter.
                .min(move || min.map(|m| number.get().map_or(m, |n| n.min(m))))
                .max(move || max.map(|m| number.get().map_or(m, |n| n.max(m))))
                .on_change(move |next: &Option<f64>| {
                    change(next.map(|n| n.to_string()).unwrap_or_default())
                })
                .on_submit(move |_: &Option<f64>| submit())
                .placeholder(placeholder)
                .w(px(TEXT_BOX_WIDTH))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .disabled(self.disabled)
                .into_element()
        } else {
            let mut input = text_box(self.id(&field.id), field.label.clone())
                .accessibility_described_by(move || Some(details))
                .value(read)
                .on_change(move |text: &str| change(text.to_owned()))
                .on_submit(move |_: &str| submit())
                .placeholder(placeholder)
                .w(px(TEXT_BOX_WIDTH))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .disabled(self.disabled);
            if matches!(field.kind, FieldKind::Path { .. }) {
                input = input.app_class("font-mono");
            }
            input.into_element()
        };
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
                                on_change(
                                    &id,
                                    SettingChange::Value(Some(Value::String(
                                        path.display().to_string(),
                                    ))),
                                );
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
        let mut box_ = text_box(self.id(&field.id), field.label.clone())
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
                    on_change(&field.id, SettingChange::Value(value));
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

/// The native combobox filters titles. Include matching metadata while
/// searching, keeping the selected title short when the popup closes.
/// A secret's opaque reference is only ever used as its selection key.
fn choice_items(options: &[SelectChoice], typed: &str, secret: bool) -> Vec<SelectItem> {
    let needle = typed.trim().to_lowercase();
    let mut items = Vec::new();
    let all = options.iter().collect::<Vec<_>>();
    for (group, members) in grouped(&all) {
        for option in members {
            let Some(matched) = [
                Some(&option.label),
                option.description.as_ref(),
                group.as_ref(),
                (!secret).then_some(&option.value),
            ]
            .into_iter()
            .flatten()
            .find(|title| title.to_lowercase().contains(&needle)) else {
                continue;
            };
            let title = if matched == &option.label {
                option.label.clone()
            } else {
                format!("{} · {matched}", option.label)
            };
            let mut item = SelectItem::new(option.value.clone(), title);
            if let Some(group) = &group {
                item = item.group(group.clone());
            }
            items.push(item);
        }
    }
    items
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
    details: ElementRef,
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
    row.child(
        view()
            .element_ref(&details)
            .child(error)
            .child(note_text(note)),
    )
    .into_element()
}

fn note_text(note: Option<Note>) -> AnyElement {
    match note {
        Some(Note::Problem(problem)) => text(problem)
            .role(AccessibilityRole::Alert)
            .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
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
                .role(AccessibilityRole::Alert)
                .accessibility_live_region(|| nsh_core::LiveRegion::Assertive)
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::destructive_text())
        },
    )
}

fn text_box(test_id: String, label: String) -> nsh_core::element::Input {
    input(label)
        .test_id(&test_id)
        .px(px(9.0))
        .py(px(6.0))
        .border_1()
        .border_color(palette::field_border())
        .bg(palette::card_inset_bg())
        .rounded(px(7.0))
        .text_color(palette::text_primary())
}

pub use crate::controls::switch;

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
        let valid = url.starts_with("https://") || url.starts_with("http://");
        body = body.child(
            nsh_base::link()
                .focus_visible(crate::controls::focus_ring)
                .disabled(!valid)
                .href(valid.then(|| SharedString::from(url)))
                .accessibility_label(link.label.clone())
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
            ("", vec!["acme.MKT", "acme.OPS", "opus", "sonnet"]),
            ("   ", vec!["acme.MKT", "acme.OPS", "opus", "sonnet"]),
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
            let items = choice_items(&options, typed, false);
            assert_eq!(
                items
                    .iter()
                    .map(|item| item.value.as_str())
                    .collect::<Vec<_>>(),
                expected,
                "{typed:?}"
            );
        }
    }

    #[test]
    fn secret_ids_are_only_selection_keys() {
        let options = [SelectChoice::new("secret-reference", "Deploy token").with_group("Keys")];
        assert!(choice_items(&options, "secret-reference", true).is_empty());
        for search in ["", "deploy", "keys"] {
            let choices = choice_items(&options, search, true);
            assert_eq!(choices.len(), 1);
            assert_eq!(choices[0].value.as_str(), "secret-reference");
            assert!(!choices[0].title.contains("secret-reference"));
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
