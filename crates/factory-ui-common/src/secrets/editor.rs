//! Source control shared by Settings, project variables and GitHub sign-in.
//! Only a search started by a person can produce a selection. Neither switching sources nor
//! refreshing providers ever copies a masked draft into the lookup field.

use std::cell::Cell;

use factory_module_api::secret_provider::{FindRequest, Operation};
use factory_secrets::{
    CancellationToken, Destination, KEYCHAIN_MODULE, MutationKind, PendingOutcome, SecretOrigin,
    SecretRecord, Selection, SelectionPage,
};
use factory_store::{self as store, SecretInput, StoreKey};
use factory_ui_kit::{long_text::TextInRow, palette};
use nsh_core::prelude::*;

use super::{card_divider, input, pill_toggle, small_action_button};

fn key(d: &Destination) -> StoreKey {
    (d.module.clone(), d.store.id.clone())
}

fn label(d: &Destination, all: &[Destination]) -> String {
    if d.module == KEYCHAIN_MODULE {
        return "Keychain".to_owned();
    }
    let mut name = format!("{} · {}", d.module_label, d.store.label);
    if all.iter().any(|other| {
        key(other) != key(d)
            && d.module_label == other.module_label
            && d.store.label == other.store.label
    }) {
        name.push_str(&format!(" ({}/{})", d.module, d.store.id));
    }
    name
}

fn detail(body: impl Into<String>) -> View {
    view().min_w(px(0.)).child(
        text(body.into())
            .shrink_and_wrap()
            .text_size(px(11.5))
            .text_color(palette::text_secondary()),
    )
}

fn available(d: &Destination, op: Operation) -> bool {
    d.store.error.is_none() && d.store.supports(op)
}

fn operations(d: &Destination) -> String {
    if let Some(e) = d.store.error {
        return e.to_string();
    }
    [
        (Operation::Read, "Read"),
        (Operation::Find, "Link existing"),
        (Operation::Create, "Store new"),
        (Operation::Replace, "Replace"),
        (Operation::Delete, "Delete"),
        (Operation::Status, "Check writes"),
    ]
    .into_iter()
    .filter_map(|(op, label)| d.store.supports(op).then_some(label))
    .collect::<Vec<_>>()
    .join(" · ")
}

pub(super) fn storage_choices(mut card: View) -> View {
    let all = store::secret_destinations();
    let preferred = store::preferred_secret_store();
    let mut choices = view().gap(px(8.)).px(px(16.)).py(px(10.));
    let mut any_external = false;
    for (module, name) in store::secret_providers() {
        if module == KEYCHAIN_MODULE {
            continue;
        }
        any_external = true;
        let mut stores = view().gap(px(4.));
        let mut found = false;
        for d in all.iter().filter(|d| d.module == module) {
            found = true;
            stores = stores
                .child(detail(label(d, &all)))
                .child(detail(operations(d)));
        }
        if !found {
            stores = stores.child(detail(format!(
                "{name} · No stores available. Check the module's accounts."
            )));
        }
        choices = choices.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(10.))
                .child(stores.flex_1().min_w(px(0.)))
                .child(small_action_button(
                    &format!("secret-provider-{module}"),
                    "Module Settings",
                    move || store::open_secret_provider(&module),
                )),
        );
    }
    let resolved = all
        .iter()
        .any(|d| key(d) == preferred && available(d, Operation::Create));
    let unresolved =
        !resolved && (preferred.0 != KEYCHAIN_MODULE || !store::keychain_provider_enabled());
    if unresolved {
        let module = preferred.0.clone();
        choices = choices
            .child(detail(format!(
                "Preferred store unavailable ({}/{}). Choose a store before saving.",
                preferred.0, preferred.1
            )))
            .child(small_action_button(
                "secret-preferred-repair",
                "Reconnect",
                move || store::open_secret_provider(&module),
            ));
    }
    let writable = all
        .iter()
        .filter(|d| available(d, Operation::Create))
        .collect::<Vec<_>>();
    if writable.len() > 1 || unresolved || (!resolved && any_external) {
        let mut options = nsh_base::radio_group()
            .test_id("secret-preferred")
            .accessibility_label("Default for new secrets")
            .flex_row()
            .flex_wrap()
            .gap(px(6.));
        for d in writable {
            let dest = key(d);
            let active = preferred == dest;
            options = options.child(
                pill_toggle(
                    &format!("secret-prefer-{}-{}", dest.0, dest.1),
                    &label(d, &all),
                    move || active,
                    move || store::prefer_secret_store(dest.clone()),
                )
                .min_w(px(0.))
                .flex_shrink(1.),
            );
        }
        choices = choices
            .child(detail(
                "Default for new secrets · Saved items and open drafts keep their store.",
            ))
            .child(options);
    }
    choices = choices.child(
        view()
            .flex_row()
            .flex_wrap()
            .gap(px(8.))
            .child(small_action_button(
                "secret-stores-refresh",
                "Refresh Stores",
                store::refresh_secret_destinations,
            ))
            .child(small_action_button(
                "secret-stores-modules",
                "Manage Modules",
                store::open_modules_preferences,
            )),
    );
    card = card.child(card_divider()).child(choices);
    card
}

#[derive(Clone, Copy)]
pub struct SecretDraft {
    destination: Signal<StoreKey>,
    bound: Signal<Option<(String, u64)>>,
    session: Signal<u64>,
    link: Signal<bool>,
    pub value: Signal<String>,
    query: Signal<String>,
    exact: Signal<bool>,
    pending: Signal<bool>,
    cancel: Signal<Option<CancellationToken>>,
    page: Signal<Option<SelectionPage>>,
    choice: Signal<Option<Selection>>,
    error: Signal<Option<String>>,
}

impl SecretDraft {
    pub fn new() -> Self {
        let draft = Self {
            bound: signal(None),
            session: signal(0),
            destination: signal(untracked(store::preferred_secret_store)),
            link: signal(false),
            value: signal(String::new()),
            query: signal(String::new()),
            exact: signal(true),
            pending: signal(false),
            cancel: signal_with(None, SignalEquals::Never),
            page: signal_with(None, SignalEquals::Never),
            choice: signal(None),
            error: signal(None),
        };
        let last = Cell::new(untracked(store::secret_discovery));
        effect(move || {
            let discovery = store::secret_discovery();
            if last.replace(discovery) != discovery {
                // A sign-out, process change or profile switch retires the draft's authority.
                draft.clear_fields();
            }
        });
        cleanup(move || {
            if let Some(Some(cancel)) = draft.cancel.try_get() {
                cancel.cancel();
            }
        });
        draft
    }

    pub fn open(self, record: Option<&SecretRecord>) {
        self.clear();
        self.bound.set(record.map(|r| (r.id.clone(), r.revision)));
        self.destination.set(
            record
                .map(|r| (r.binding.module.clone(), r.binding.store.clone()))
                .unwrap_or_else(store::preferred_secret_store),
        );
        self.link.set(record.is_some_and(link_only));
    }

    /// A save may outlive its form. Don't erase another draft opened in the same pane.
    pub fn on_saved(self, done: impl FnOnce() + 'static) -> impl FnOnce() + 'static {
        let session = self.session.get_untracked();
        move || {
            if self.session.try_get() == Some(session) {
                done();
            }
        }
    }

    pub fn clear(self) {
        if let Some(session) = untracked(|| self.session.try_get()) {
            self.session.try_set(session.wrapping_add(1));
        }
        self.clear_fields();
    }

    fn clear_fields(self) {
        self.value.try_set(String::new());
        self.query.try_set(String::new());
        self.exact.try_set(true);
        self.discard_results();
    }

    fn discard_results(self) {
        if let Some(Some(token)) = self.cancel.try_get() {
            token.cancel();
            self.cancel.try_set(None);
            self.page.try_set(None);
            self.choice.try_set(None);
        }
        self.pending.try_set(false);
        self.error.try_set(None);
    }

    fn lookup(self, destination: Destination, cursor: Option<String>) {
        let request = FindRequest {
            query: self.query.get_untracked(),
            exact: self.exact.get_untracked(),
            cursor,
        };
        self.discard_results();
        if request.query.trim().is_empty() {
            self.error
                .set(Some("Enter a reference or search term.".into()));
            return;
        }
        let token = CancellationToken::new();
        self.pending.set(true);
        self.cancel.set(Some(token.clone()));
        store::find_secret(destination, request, token, move |result| {
            self.pending.try_set(false);
            match result {
                Ok(page) => {
                    self.page.try_set(Some(page));
                }
                Err(error) => {
                    self.error.try_set(Some(error));
                }
            }
        });
    }

    fn select(self, destination: &Destination, link: bool) {
        if self.destination.get_untracked() != key(destination) || self.link.get_untracked() != link
        {
            batch(|| {
                self.clear();
                self.destination.set(key(destination));
                self.link.set(link);
            })
        }
    }

    /// Preserves an existing binding while editing its expiry even when its store is offline.
    pub fn submission(
        self,
        existing: Option<&SecretRecord>,
        affected: Vec<SecretRecord>,
    ) -> Option<SecretInput> {
        self.error.set(None);
        let fail = |reason: &str| {
            self.error.set(Some(reason.to_owned()));
            None
        };
        if self.bound.get_untracked() != existing.map(|r| (r.id.clone(), r.revision)) {
            return fail("The binding changed. Reopen the editor.");
        }
        let selected = self.destination.get_untracked();
        if self.link.get_untracked() {
            if let Some(choice) = self
                .choice
                .get_untracked()
                .filter(|c| key(c.destination()) == selected)
            {
                return Some(SecretInput::link(choice));
            }
            if existing.is_some() && self.query.get_untracked().is_empty() {
                return Some(SecretInput::expiry());
            }
            return fail("Find and choose the item or field to link.");
        }
        let value = self.value.get_untracked();
        if let Some(r) = existing {
            if value.is_empty() {
                return Some(SecretInput::expiry());
            }
            if link_only(r) || selected != (r.binding.module.clone(), r.binding.store.clone()) {
                return fail("The binding changed. Reopen the editor.");
            }
            return Some(SecretInput::replace(value, affected));
        }
        if value.is_empty() {
            return fail("Enter a secret value.");
        }
        if store::demo_mode() {
            return Some(SecretInput::expiry());
        }
        let Some(destination) = store::secret_destinations()
            .into_iter()
            .find(|d| key(d) == selected && available(d, Operation::Create))
        else {
            return fail("Choose an available, writable store.");
        };
        Some(SecretInput::create(destination, value))
    }

    /// A bound managed item cannot move to another provider by typing a replacement.
    pub fn editor(self, value_id: &str, existing: Option<&SecretRecord>) -> View {
        if self.bound.get() != existing.map(|r| (r.id.clone(), r.revision)) {
            return detail("The binding changed. Reopen the editor.");
        }
        if let Some(pending) = existing.and_then(|r| r.pending.as_ref())
            && (pending.outcome == PendingOutcome::Pending
                || pending.kind == MutationKind::Delete
                    && pending.outcome == PendingOutcome::Failed)
        {
            return detail("Resolve the outstanding operation before editing.");
        }
        let all = store::secret_destinations();
        let selected = self.destination.get();
        let current = all.iter().find(|d| key(d) == selected);
        let linked = self.link.get();
        let mut form = view().gap(px(7.)).min_w(px(0.));
        let can_choose = existing.is_none_or(link_only);
        let can_select = |d: &&Destination| {
            available(d, Operation::Find) || (existing.is_none() && available(d, Operation::Create))
        };
        let options = all.iter().filter(can_select).collect::<Vec<_>>();
        if can_choose
            && (options.len() > 1 || !options.iter().any(|d| key(d) == selected))
            && !options.is_empty()
        {
            let mut picker = nsh_base::radio_group()
                .accessibility_label("Secret store")
                .test_id(&format!("{value_id}-stores"))
                .flex_row()
                .flex_wrap()
                .gap(px(6.));
            for d in options {
                let active = selected == key(d);
                let dest = d.clone();
                let to_link = existing.is_some()
                    || !available(&dest, Operation::Create)
                    || (linked && available(&dest, Operation::Find));
                picker = picker.child(
                    pill_toggle(
                        &format!("{value_id}-store-{}-{}", d.module, d.store.id),
                        &label(d, &all),
                        move || active,
                        move || self.select(&dest, to_link),
                    )
                    .min_w(px(0.))
                    .flex_shrink(1.),
                );
            }
            form = form.child(picker);
        }
        if let Some(d) = current {
            if existing.is_none()
                && available(d, Operation::Find)
                && available(d, Operation::Create)
            {
                let to_create = d.clone();
                let to_link = d.clone();
                form = form.child(
                    nsh_base::radio_group()
                        .accessibility_label("Secret action")
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(pill_toggle(
                            &format!("{value_id}-create"),
                            "Store new",
                            move || !linked,
                            move || self.select(&to_create, false),
                        ))
                        .child(pill_toggle(
                            &format!("{value_id}-link"),
                            "Link existing",
                            move || linked,
                            move || self.select(&to_link, true),
                        )),
                );
            }
            if linked && available(d, Operation::Find) {
                form = form
                    .child(detail(format!(
                        "Link existing · {}. Choose a field, then save to confirm. The vault stays unchanged.",
                        label(d, &all)
                    )))
                    .child(self.find_form(value_id, d));
            } else if !linked && available(d, write_operation(existing)) {
                let intro = if existing.is_some() {
                    "Replace in"
                } else {
                    "Store new in"
                };
                form = form
                    .child(detail(format!(
                        "{intro} {}. {} receives the value.",
                        label(d, &all),
                        d.module_label
                    )))
                    .child(self.masked_input(value_id, existing.is_some()));
            } else if existing.is_some() {
                form = form.child(detail(
                    "This store cannot change this value now. You can edit the expiry date.",
                ));
            } else {
                form = form.child(detail("Choose an available store."));
            }
        } else if store::demo_mode() {
            form = form.child(self.masked_input(value_id, false));
        } else {
            let module = selected.0.clone();
            form = form.child(detail(format!(
                "Selected store unavailable ({}/{}). Refresh stores or choose another store.",
                module, selected.1
            )));
            if module != KEYCHAIN_MODULE || !store::keychain_provider_enabled() {
                form = form.child(small_action_button(
                    &format!("{value_id}-repair"),
                    "Module Settings",
                    move || store::open_secret_provider(&module),
                ));
            }
        }
        form.child(dynamic(move || self.error.get().map(detail)))
    }

    fn masked_input(self, id: &str, update: bool) -> impl IntoElement {
        let label = if update { "New value" } else { "Secret value" };
        input(label)
            .test_id(id)
            .masked(true)
            .value(move || self.value.get())
            .on_change(move |v: &str| self.value.set(v.to_owned()))
            .placeholder(label)
            .app_class("font-mono")
            .px(px(10.))
            .py(px(6.))
            .rounded(px(7.))
            .border_1()
            .border_color(palette::field_border())
            .bg(palette::card_bg())
            .text_size(px(12.5))
            .text_color(palette::text_primary())
    }

    fn find_form(self, id: &str, d: &Destination) -> View {
        let mut body = view().gap(px(7.));
        if d.store.search {
            let mut kind = nsh_base::radio_group()
                .accessibility_label("Lookup method")
                .flex_row()
                .flex_wrap()
                .gap(px(6.));
            for (exact, name) in [(true, "Exact reference"), (false, "Search")] {
                kind = kind.child(pill_toggle(
                    &format!("{id}-exact-{exact}"),
                    name,
                    move || self.exact.get() == exact,
                    move || {
                        self.clear();
                        self.exact.set(exact);
                    },
                ));
            }
            body = body.child(kind);
        }
        let dest = d.clone();
        let label = if self.exact.get() {
            "Item or field reference"
        } else {
            "Search terms"
        };
        body = body.child(
            view()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    input(label)
                        .test_id(&format!("{id}-query"))
                        .flex_1()
                        .value(move || self.query.get())
                        .on_change(move |v: &str| {
                            self.discard_results();
                            self.query.set(v.to_owned());
                        })
                        .placeholder(label)
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .border_1()
                        .border_color(palette::field_border())
                        .bg(palette::card_bg())
                        .text_size(px(12.5))
                        .text_color(palette::text_primary()),
                )
                .child(small_action_button(
                    &format!("{id}-find"),
                    "Find",
                    move || self.lookup(dest.clone(), None),
                )),
        );
        if self.pending.get() {
            body = body.child(small_action_button(
                &format!("{id}-stop"),
                "Cancel Lookup",
                move || self.clear(),
            ));
        }
        if let Some(page) = self.page.get() {
            if page.candidates.is_empty() {
                body = body.child(detail("No matching items."));
            }
            let mut results = nsh_base::radio_group()
                .accessibility_label("Choose an item or field")
                .gap(px(5.));
            for (i, choice) in page.candidates.into_iter().enumerate() {
                let item = choice.candidate();
                let label = match &item.field {
                    Some(field) => format!("{} · {field}", item.label),
                    None => item.label.clone(),
                };
                let active = choice.clone();
                results = results.child(
                    pill_toggle(
                        &format!("{id}-item-{i}"),
                        &label,
                        move || self.choice.with(|s| s.as_ref() == Some(&active)),
                        move || self.choice.set(Some(choice.clone())),
                    )
                    .min_w(px(0.)),
                );
            }
            body = body.child(results);
            if let Some(cursor) = page.next {
                let dest = d.clone();
                body = body.child(small_action_button(
                    &format!("{id}-next"),
                    "Next Page",
                    move || self.lookup(dest.clone(), Some(cursor.clone())),
                ));
            }
        }
        body
    }
}

impl Default for SecretDraft {
    fn default() -> Self {
        Self::new()
    }
}

fn write_operation(existing: Option<&SecretRecord>) -> Operation {
    if existing.is_none_or(|r| {
        r.pending
            .as_ref()
            .is_some_and(|p| p.kind == MutationKind::Create)
    }) {
        Operation::Create
    } else {
        Operation::Replace
    }
}

pub(super) fn link_only(record: &SecretRecord) -> bool {
    record.binding.origin == SecretOrigin::Linked
        || record
            .pending
            .as_ref()
            .is_some_and(|p| p.outcome == PendingOutcome::Unknown)
}

pub fn origin(record: &SecretRecord) -> &'static str {
    if record
        .pending
        .as_ref()
        .is_some_and(|p| p.kind == MutationKind::Create)
    {
        "Unconfirmed"
    } else if record.binding.origin == SecretOrigin::Linked {
        "Linked"
    } else {
        "Managed"
    }
}

pub fn remove_label(record: &SecretRecord, keychain: &'static str) -> &'static str {
    if record.binding.is_keychain() {
        keychain
    } else if record.binding.origin == SecretOrigin::Linked {
        "Unlink"
    } else {
        "Remove from Bruk"
    }
}

/// Never display the reference, query, current value or provider error body in a saved row.
pub fn repair(record: &SecretRecord) -> View {
    let destinations = store::secret_destinations();
    let mut panel = view().gap(px(5.));
    let Some(message) = store::secret_repair(record, &destinations) else {
        if record.state == factory_secrets::SecretState::NeedsValue {
            panel = panel.child(detail("Item missing. Update this secret before using it."));
        }
        return panel;
    };
    panel = panel.child(detail(message));
    let mut actions = view().flex_row().flex_wrap().gap(px(6.));
    if !record.binding.is_keychain() || !store::keychain_provider_enabled() {
        let module = record.binding.module.clone();
        actions = actions.child(small_action_button(
            &format!("secret-reconnect-{}", record.id),
            "Module Settings",
            move || store::open_secret_provider(&module),
        ));
    }
    actions = actions.child(small_action_button(
        &format!("secret-recheck-{}", record.id),
        "Check Again",
        store::refresh_secret_destinations,
    ));
    if let Some(pending) = &record.pending {
        let operation = record.clone();
        panel = panel.child(detail(format!(
            "Inspect {} in {}. Operation {}. Checking never repeats a write.",
            record.binding.item_label, record.binding.store_label, pending.operation_id
        )));
        if pending.outcome != PendingOutcome::Pending {
            let discard = move || {
                let reviewed = operation.clone();
                crate::confirmation::confirm_destructive(
                    format!("Discard the operation for {}?", reviewed.name),
                    "This stops checking the operation and leaves the vault untouched. It does not confirm that the write failed. An unconfirmed new secret will be removed from Bruk.",
                    "Discard Operation",
                    move || store::abandon_secret_operation(reviewed),
                );
            };
            actions = actions.child(small_action_button(
                &format!("secret-abandon-{}", record.id),
                "Discard Operation",
                discard,
            ));
        }
        if pending.outcome == PendingOutcome::Unknown {
            panel = panel.child(detail(
                "Discarding the local operation does not change the vault. A manual link stays linked and never grants ownership.",
            ));
        }
    }
    panel.child(actions)
}

pub fn recipients(record: &SecretRecord, affected: &[SecretRecord]) -> View {
    let mut body = view().gap(px(5.));
    let projects = store::secret_projects(record);
    let modules = store::module_host()
        .map(|h| h.secret_recipients(&record.id))
        .unwrap_or_default();
    if !projects.is_empty() {
        body = body.child(detail(format!(
            "Projects using this secret · {}",
            projects.join(", ")
        )));
    }
    if !modules.is_empty() {
        body = body.child(detail(format!(
            "Modules with access · {}",
            modules.join(", ")
        )));
    }
    if !affected.is_empty() && record.binding.origin == SecretOrigin::Managed {
        let names = affected
            .iter()
            .map(|r| format!("{} ({})", r.name, store::secret_scope(r)))
            .collect::<Vec<_>>()
            .join(", ");
        body = body.child(detail(format!(
            "Replacing this value may also affect {names}. You cannot delete the vault item while these bindings exist. Removing it from Bruk leaves the other links intact."
        )));
    }
    body
}

pub(super) fn remote_delete(record: &SecretRecord, affected: &[SecretRecord]) -> View {
    let pending = record.pending.as_ref();
    if record.binding.origin != SecretOrigin::Managed
        || record.binding.is_keychain()
        || !affected.is_empty()
        || record.binding.item_id.is_none()
        || pending
            .is_some_and(|p| p.outcome != PendingOutcome::Failed || p.kind != MutationKind::Delete)
        || !store::secret_destinations().iter().any(|d| {
            d.module == record.binding.module
                && d.store.id == record.binding.store
                && available(d, Operation::Delete)
        })
    {
        return view();
    }
    if store::unidentified_bindings(record) {
        return detail(
            "Another binding in this store has no item ID. Remove this secret from Bruk to leave the vault intact.",
        );
    }
    let reviewed = record.clone();
    let label = if pending.is_some() {
        "Retry Vault Deletion…"
    } else {
        "Delete Vault Item…"
    };
    let confirm = move || {
        let confirmed = reviewed.clone();
        crate::confirmation::confirm_destructive(
            format!(
                "Delete {} from {}?",
                confirmed.binding.item_label, confirmed.binding.store_label
            ),
            "The provider will delete this item, including its other fields. Other profiles and applications may still use it. Choose Remove from Bruk instead to keep the vault item.",
            "Delete Vault Item",
            move || store::delete_remote_secret(confirmed),
        );
    };
    view().flex_row().child(small_action_button(
        &format!("secret-delete-vault-{}", record.id),
        label,
        confirm,
    ))
}
