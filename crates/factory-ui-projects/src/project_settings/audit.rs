//! Personal choices apply to one project. A signed policy takes precedence.
use factory_store::{self as store, audit::Preferences};
use factory_types::ProjectId;
use factory_ui_common::controls::input;
use factory_ui_kit::palette;
use nsh_core::prelude::*;

use super::{
    card_divider, form_row_label, grouped_card, primary_button, secondary_button,
    toggle_row_with_id,
};

pub(super) fn section() -> impl IntoElement {
    // Scope the form, in-flight requests and masked draft to this project.
    // Switching projects disposes the previous owner and cancels its reads.
    each(
        || store::selected_project_id().into_iter().collect::<Vec<_>>(),
        |id| *id,
        |id, _| card(id.get_untracked()),
    )
}

#[derive(Clone, PartialEq)]
enum State {
    Loading,
    Saving,
    Error(&'static str),
    Ready(Preferences),
}

#[derive(Clone, Copy)]
struct Form {
    owner: Owner,
    project: ProjectId,
    state: Signal<State>,
    feedback: Signal<Option<Result<&'static str, &'static str>>>,
    identity: Signal<bool>,
    sending: Signal<bool>,
    endpoint: Signal<String>,
    authorization: Signal<String>,
}

impl Form {
    fn reload(self) {
        self.state.set(State::Loading);
        self.feedback.set(None);
        self.authorization.set(String::new());
        self.owner.run(|| {
            spawn(async move {
                self.loaded(store::audit::preferences(self.project).await, true);
            });
        });
    }

    fn loaded(self, result: Result<Preferences, &'static str>, reset: bool) {
        match result {
            Err(error) => self.state.set(State::Error(error)),
            Ok(active) => {
                if reset || !active.editable {
                    self.identity.set(active.git_identity);
                    self.sending.set(active.destination.is_some());
                    self.endpoint
                        .set(active.destination.clone().unwrap_or_default());
                }
                self.state.set(State::Ready(active));
            }
        }
    }

    fn save(self) {
        let State::Ready(active) = self.state.get_untracked() else {
            return;
        };
        if !active.editable || store::selected_project_id() != Some(self.project) {
            return;
        }
        let identity = self.identity.get_untracked();
        let destination = self
            .sending
            .get_untracked()
            .then(|| self.endpoint.get_untracked());
        let mut credential = String::new();
        self.authorization
            .update(|value| credential = std::mem::take(value));
        self.state.set(State::Saving);
        self.owner.run(|| {
            spawn(async move {
                match store::audit::save_preferences(
                    self.project,
                    identity,
                    destination,
                    credential,
                )
                .await
                {
                    Ok(saved) => {
                        self.feedback
                            .set(Some(Ok("Saved audit evidence settings.")));
                        self.loaded(Ok(saved), true);
                    }
                    Err(error) => {
                        // A policy may have changed while the form was open.
                        // Keep the non-secret draft only for unchanged settings.
                        let latest = store::audit::preferences(self.project).await;
                        let reset = latest.as_ref().ok() != Some(&active);
                        self.feedback.set(Some(Err(error)));
                        self.loaded(latest, reset);
                    }
                }
            });
        });
    }
}

fn card(project: ProjectId) -> impl IntoElement {
    let form = Form {
        project,
        owner: Owner::current(),
        state: signal(State::Loading),
        feedback: signal(None),
        identity: signal(false),
        sending: signal(false),
        endpoint: signal(String::new()),
        authorization: signal(String::new()),
    };
    form.reload();
    grouped_card("Audit evidence")
        .test_id("ps-audit-settings")
        .child(card_divider())
        .child(dynamic(move || {
            let reload = secondary_button("ps-audit-reload", "Reload settings", move || form.reload());
            let buttons = view()
                .flex_row()
                .flex_wrap()
                .gap(px(8.))
                .px(px(16.))
                .pb(px(12.));
            match form.state.get() {
                State::Loading => note("Reading evidence settings…").into_element(),
                State::Saving => note("Saving evidence settings…").into_element(),
                State::Error(error) => view()
                    .child(message(error, true))
                    .child(buttons.child(reload))
                    .into_element(),
                State::Ready(active) => {
                    let mut body = view().child(note(active.summary));
                    let mut actions = buttons;
                    if active.editable {
                        body = body.child(editor(form));
                        actions = actions.child(primary_button(
                            "ps-audit-save",
                            "Save audit settings",
                            move || form.save(),
                        ));
                    } else {
                        body = body.child(
                            view().test_id("ps-audit-managed").child(note(
                                "These settings are read-only. Reload to check for changes.",
                            )),
                        );
                    }
                    body
                        .child(dynamic(move || match form.feedback.get() {
                            Some(Ok(saved)) => message(saved, false).into_element(),
                            Some(Err(error)) => message(error, true).into_element(),
                            None => view().into_element(),
                        }))
                        .child(actions.child(reload))
                        .into_element()
                }
            }
        }))
}

fn note(value: impl Into<String>) -> impl IntoElement {
    text(value.into())
        .px(px(16.))
        .py(px(10.))
        .text_size(px(12.5))
        .text_color(palette::text_secondary())
}

fn message(value: &'static str, error: bool) -> impl IntoElement {
    text(value)
        .test_id(if error {
            "ps-audit-error"
        } else {
            "ps-audit-saved"
        })
        .px(px(16.))
        .pb(px(10.))
        .text_size(px(12.5))
        .text_color(if error {
            palette::destructive_text()
        } else {
            palette::text_secondary()
        })
}

fn editor(form: Form) -> impl IntoElement {
    view()
        .child(card_divider())
        .child(dynamic(move || {
            toggle_row_with_id(
                Some("ps-audit-identity".into()),
                "Include Git names and email addresses",
                "Add the author and committer from each observed commit to new signed records.",
                form.identity.get(),
                move || {
                    form.feedback.set(None);
                    form.identity.update(|on| *on = !*on);
                },
            ).into_element()
        }))
        .child(card_divider())
        .child(dynamic(move || {
            toggle_row_with_id(
                Some("ps-audit-delivery".into()),
                "Send signed evidence to an OpenTelemetry Logs receiver",
                "New records sent from this Mac include run, repository and account identifiers, revisions, decisions, outcomes and any Git details enabled above.",
                form.sending.get(),
                move || {
                    form.feedback.set(None);
                    form.authorization.set(String::new());
                    form.sending.update(|on| *on = !*on);
                },
            ).into_element()
        }))
        .child(when(move || form.sending.get(), move || receiver(form)))
        .child(note("Local signing and file export stay available. Turn delivery off and save to forget the endpoint and credential."))
}

fn receiver(form: Form) -> impl IntoElement {
    view()
        .child(field(
            "Logs endpoint",
            "ps-audit-endpoint",
            "https://example.org/v1/logs",
            form.endpoint,
            false,
            move || {
                // A typed credential must never follow an edited endpoint.
                form.feedback.set(None);
                form.authorization.set(String::new());
            },
        ))
        .child(field(
            "Authorization",
            "ps-audit-authorization",
            "Bearer …",
            form.authorization,
            true,
            move || form.feedback.set(None),
        ))
        .child(note("Enter the full Authorization header value. Bruk stores it in Keychain. Leave it blank to keep the credential for the same endpoint."))
        .child(note("Delivery can resume for records already queued for this endpoint. Bruk never sends earlier local-only records."))
}

fn field(
    label: &'static str,
    id: &'static str,
    placeholder: &'static str,
    value: Signal<String>,
    masked: bool,
    changed: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .px(px(16.))
        .py(px(5.))
        .child(form_row_label(label))
        .child(
            input(label)
                .test_id(id)
                .flex_1()
                .min_w(px(0.))
                .masked(masked)
                .placeholder(placeholder)
                .value(move || value.get())
                .on_change(move |s: &str| {
                    changed();
                    value.set(s.to_owned());
                })
                .px(px(10.))
                .py(px(6.))
                .rounded(px(7.))
                .border_1()
                .border_color(palette::field_border())
                .bg(palette::card_inset_bg())
                .text_size(px(12.5))
                .text_color(palette::text_primary()),
        )
}
