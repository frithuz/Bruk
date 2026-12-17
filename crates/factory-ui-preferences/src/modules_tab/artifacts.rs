//! Bruk owns this card and its Apply action. Module forms cannot add,
//! enable or edit any of its fields.
use super::*;
use factory_store::artifacts::access::{self, Page, Scope};
use factory_ui_common::settings_form::{action_button, primary_button};

pub(super) fn panel(module: &str, busy: bool) -> impl IntoElement {
    let selected = signal(None);
    let mut picker = view()
        .flex_row()
        .flex_wrap()
        .gap(px(8.))
        .px(px(16.))
        .pb(px(12.));
    // A project can still have grants and pending deliveries while archived.
    let archived = store::archived_project_ids();
    for project in store::tracked_project_ids()
        .into_iter()
        .chain(archived.iter().copied())
    {
        if let Some(p) = store::project_by_id(project) {
            let name = if archived.contains(&project) {
                format!("{} (archived)", p.name)
            } else {
                p.name
            };
            picker = picker.child(
                secondary_button(name, move || selected.set(Some(project)))
                    .test_id(&id(module, &format!("artifact-project-{project}")))
                    .disabled(busy),
            );
        }
    }
    let module = module.to_owned();
    card("Artifact access")
        .child(card_divider())
        .child(muted_row("Automatic publishing starts off. Choose a project to review access separately from OpenTelemetry, signed evidence and agents."))
        .child(picker)
        .child(dynamic(move || {
            selected.get().map(|project| editor(module.clone(), project))
        }))
}

fn editor(module: String, project: u64) -> AnyElement {
    let loaded = signal_with(None, SignalEquals::Never);
    let message = signal("");
    let updating = signal(false);
    let refresh = move || {
        loaded.set(None);
        let module = module.clone();
        spawn(async move {
            loaded.set(Some(access::review(module, project).await));
        });
    };
    refresh();
    view()
        .child(card_divider())
        .child(dynamic(move || match loaded.get() {
            Some(Ok(page)) => {
                let selection = access::status::Selection::destination(&page);
                view()
                    .child(choices(page, message, loaded, updating))
                    .child(card_divider())
                    .child(view().p(px(16.)).child(dynamic(move || {
                        // Reload as soon as an individual send returns.
                        message.get();
                        factory_ui_common::artifacts::archive(selection.clone(), "prefs")
                    })))
                    .into_element()
            }
            Some(Err(error)) => muted_row(error).into_element(),
            None => muted_row("Checking destination and access…").into_element(),
        }))
        .child(dynamic(move || {
            let value = message.get();
            (!value.is_empty()).then(|| muted_row(value))
        }))
        .child(
            view().px(px(16.)).pb(px(12.)).flex_row().child(
                secondary_button("Refresh".into(), refresh)
                    .disabled(move || loaded.with(Option::is_none) || updating.get()),
            ),
        )
        .into_element()
}

type Loaded = Signal<Option<Result<Page, &'static str>>>;

fn apply(
    page: Page,
    scope: Option<Scope>,
    message: Signal<&'static str>,
    loaded: Loaded,
    updating: Signal<bool>,
) {
    let module = page.review.module.clone();
    let project = page.review.project;
    // Keep the editor mounted until its task has saved and reloaded the
    // decision. Removing the owning view would cancel the pending task.
    updating.set(true);
    message.set("Updating access…");
    spawn(async move {
        let result = page.apply(scope).await;
        let fresh = access::review(module, project).await;
        message.set(match result {
            Ok(()) if scope.is_some() => "Access approved.",
            Ok(()) => "Access revoked. Copies already sent remain at the destination.",
            Err(error) => error,
        });
        updating.set(false);
        loaded.set(Some(fresh));
    });
}

fn choices(
    page: Page,
    message: Signal<&'static str>,
    loaded: Loaded,
    updating: Signal<bool>,
) -> AnyElement {
    let review = &page.review;
    let module = &review.module;
    let approved = review.approved.as_ref().map(|g| g.scope());
    let active = review.active_scope();
    let paused = approved != active;
    let scope = signal(active.unwrap_or_default());
    let mut body = view()
        .child(identity_row("Profile", &page.profile))
        .child(value_row("Project", page.project.clone(), false))
        .child(identity_row("Module", module));
    let mut actions = view().flex_row().flex_wrap().p(px(16.)).gap(px(8.));
    if review.has_grant() {
        let p = page.clone();
        actions = actions.child(
            action_button("Revoke access".into(), true, move || {
                apply(p.clone(), None, message, loaded, updating)
            })
            .test_id(&id(module, "artifact-revoke"))
            .disabled(move || updating.get()),
        );
    }
    let Some(offer) = &review.offer else {
        return body
            .child(muted_row("Unavailable. Enable this module and configure its destination before approving access."))
            .child(actions)
            .into_element();
    };
    body = body
        .child(value_row("Destination", offer.destination.label.clone(), false))
        .child(identity_row("Recipient ID", &offer.destination.id))
        .child(identity_row("Endpoint", offer.destination.endpoint.as_deref().unwrap_or("Local destination")))
        .child(muted_row(match approved {
            Some(scope) if scope.automatic => "Approved for every new matching version and individual sends.",
            Some(_) => "Approved for individual sends only.",
            None if review.has_grant() => "Access paused. Review the changed recipient or permissions and approve again.",
            None => "Off. This module receives no artifacts from this project.",
        }))
        .child(card_divider())
        .child(muted_row("Inventory includes opaque delivery and version IDs, byte count and SHA-256. Choose at least one kind. Each revision and retry counts as a separate version."));
    let toggle = |key: &str, label: &'static str, field: fn(&mut Scope) -> &mut bool| {
        let test = id(module, &format!("artifact-{key}"));
        dynamic(move || {
            let checked = *field(&mut scope.get());
            view()
                .flex_row()
                .items_center()
                .gap(px(12.))
                .px(px(16.))
                .py(px(6.))
                .child(
                    view().flex_1().child(
                        text(label)
                            .text_size(px(12.5))
                            .text_color(palette::text_primary()),
                    ),
                )
                .child(
                    switch(label.into(), checked, move || {
                        scope.update(|s| *field(s) = !checked)
                    })
                    .test_id(&test),
                )
        })
    };
    body = body
        .child(toggle("text", "Text files", |s| &mut s.text))
        .child(toggle("json", "JSON reports", |s| &mut s.json))
        .child(toggle(
            "other",
            "All other formats, including binary files",
            |s| &mut s.other,
        ))
        .child(card_divider())
        .child(toggle(
            "format",
            "Include media type and schema version",
            |s| &mut s.format,
        ));
    if review.can_correlate {
        body = body.child(toggle(
            "executions",
            "Include roles and opaque run and step IDs for approved workflow traces",
            |s| &mut s.executions,
        ));
    }
    if offer.contribution.contents {
        body = body
            .child(toggle("contents", "Include original file contents", |s| &mut s.contents))
            .child(muted_row("Files may include private text, agent replies or binary data. Bruk blocks known credential matches. It cannot identify all secrets or inspect what encoded data means."));
    }
    if paused {
        body = body.child(muted_row("File links paused. Check the trace destination and approve links again. File publishing has its own access."));
    }
    if let Some(target) = &review.link_target {
        body = body
            .child(card_divider())
            .child(identity_row("Trace project", &target.project))
            .child(identity_row("Trace endpoint", &target.endpoint))
            .child(toggle("links", "Link confirmed files in workflow traces", |s| &mut s.links))
            .child(muted_row("Requires original file contents. Trace viewers can see the destination and object keys. Those with read access can open the exact files produced, reviewed or used by each step."));
    }
    body = body
        .child(toggle(
            "automatic",
            "Automatically send every new matching version",
            |s| &mut s.automatic,
        ))
        .child(dynamic(move || {
            let s = scope.get();
            let payload = if s.contents {
                "Inventory and original files"
            } else {
                "Inventory only"
            };
            let when = if s.automatic {
                "New versions automatically"
            } else {
                "Individual sends only"
            };
            let kinds = [
                (s.text, "Text"),
                (s.json, "JSON"),
                (s.other, "Other formats"),
            ]
            .into_iter()
            .filter_map(|(enabled, label)| enabled.then_some(label))
            .collect::<Vec<_>>();
            let mut fields = vec!["Delivery ID", "version ID", "byte count", "SHA-256"];
            if s.format {
                fields.extend(["known media type", "schema version"]);
            }
            if s.executions {
                fields.extend(["role", "opaque run and step IDs"]);
            }
            if s.links {
                fields.push("confirmed object references in this trace project");
            }
            view()
                .child(value_row("Preview", format!("{payload} · {when}"), false))
                .child(value_row(
                    "Kinds",
                    if kinds.is_empty() {
                        "None selected".into()
                    } else {
                        kinds.join(", ")
                    },
                    false,
                ))
                .child(value_row("Fields", fields.join(", "), false))
        }));
    let save = page.clone();
    actions = actions.child(
        primary_button("Approve access".into(), move || {
            apply(
                save.clone(),
                Some(scope.get_untracked()),
                message,
                loaded,
                updating,
            )
        })
        .test_id(&id(module, "artifact-approve"))
        .disabled(move || {
            let selected = scope.get();
            updating.get()
                || !selected.access().inventory
                || (selected.links && !selected.contents)
                || (!paused && Some(selected) == approved)
        }),
    );
    body.child(actions)
        .child(dynamic(move || {
            (active == Some(scope.get())).then(|| history(page.clone(), message))
        }))
        .into_element()
}

fn history(page: Page, message: Signal<&'static str>) -> AnyElement {
    let versions = signal_with(None, SignalEquals::Never);
    let busy = signal(false);
    let list = page.clone();
    view()
        .gap(px(8.))
        .px(px(16.))
        .pb(px(12.))
        .child(
            view().flex_row().child(
                secondary_button("Choose an existing version…".into(), move || {
                    let list = list.clone();
                    busy.set(true);
                    spawn(async move {
                        versions.set(Some(list.history().await));
                        busy.set(false);
                    });
                })
                .test_id(&id(&page.review.module, "artifact-history"))
                .disabled(move || busy.get()),
            ),
        )
        .child(dynamic(move || {
            let versions = match versions.get()? {
                Err(error) => return Some(muted_row(error).into_element()),
                Ok(v) if v.is_empty() => {
                    return Some(muted_row("No matching versions.").into_element());
                }
                Ok(v) => v,
            };
            let mut rows = view().gap(px(6.));
            for (index, version) in versions.into_iter().enumerate() {
                let page = page.clone();
                rows = rows.child(
                    view()
                        .flex_row()
                        .gap(px(12.))
                        .items_center()
                        .child(
                            view().flex_1().min_w(px(0.)).child(
                                text(version.label.clone())
                                    .text_size(px(12.))
                                    .text_color(palette::text_secondary()),
                            ),
                        )
                        .child(
                            secondary_button("Send version".into(), move || {
                                busy.set(true);
                                message.set("Sending selected version…");
                                let page = page.clone();
                                let version = version.clone();
                                spawn(async move {
                                    message.set(
                                        page.send(version).await.unwrap_or_else(|error| error),
                                    );
                                    busy.set(false);
                                });
                            })
                            .test_id(&format!("artifact-send-{index}"))
                            .disabled(move || busy.get()),
                        ),
                );
            }
            Some(scroll().max_h(px(208.)).child(rows).into_element())
        }))
        .into_element()
}
