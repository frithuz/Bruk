use super::*;
use store::artifacts::{CleanupPreview, preview_cleanup, refresh, revision};

pub(super) fn card() -> impl IntoElement {
    let policy = computed(|| store::preferences().advanced.artifact_retention);
    let preview = signal_with(None, SignalEquals::Never);
    let busy = signal(false);
    let message = signal(None::<String>);
    effect(move || {
        let requested = policy.get();
        let rev = revision();
        preview.set(None);
        spawn(async move {
            let result = preview_cleanup().await;
            if requested == policy.get_untracked() && rev == revision() {
                preview.set(Some(result));
            }
        });
    });
    grouped_card("Workflow artifacts")
        .child(card_divider())
        .child(dynamic(move || toggle_row(
            "Keep artifacts forever",
            "Keep local versions until you remove the project or reset Bruk. Log and worktree cleanup run independently.",
            policy.get().keep_forever,
            store::toggle_keep_artifacts_forever,
        )))
        .child(when(move || !policy.get().keep_forever, || {
            view().child(card_divider()).child(setting_row(
                "Artifact retention",
                "Days from run completion. Bruk removes eligible files at startup and protects active, held and recoverable runs.",
                integer_setting(
                    "Artifact retention in days",
                    || store::preferences().advanced.artifact_retention.days,
                    1..=3650,
                    1,
                    store::step_artifact_retention_days,
                ).suffix(text("days").pr(px(4.)).text_size(px(11.5)).text_color(palette::text_muted())),
            ))
        }))
        .child(card_divider())
        .child(dynamic(move || {
            let summary = match preview.get() {
                Some(Ok(seen)) if seen.usage.retention == policy.get() => return details(seen, busy, message),
                Some(Ok(_)) => "Settings could not be verified. Check storage and refresh.",
                Some(Err(reason)) => reason,
                None => "Checking local files…",
            };
            setting_row("Local storage", summary, secondary_button("Refresh", refresh)).into_element()
        }))
        .child(dynamic(move || message.get().map(|value| text(value)
            .px(px(16.)).pb(px(10.)).text_size(px(12.)).text_color(palette::text_secondary()))))
}

fn versions(count: usize, qualifier: &str) -> String {
    let suffix = if count == 1 { "" } else { "s" };
    format!("{count} {qualifier}version{suffix}")
}

fn details(
    seen: CleanupPreview,
    busy: Signal<bool>,
    message: Signal<Option<String>>,
) -> AnyElement {
    let usage = &seen.usage;
    let mut content = view().child(setting_row(
        "Local storage",
        format!(
            "{} bytes · {} · {} missing",
            usage.bytes,
            versions(usage.versions, "local "),
            usage.missing
        ),
        secondary_button_id("prefs-artifacts-refresh", "Refresh", refresh),
    ));
    if !usage.affected.is_empty() {
        let mut list = view().gap(px(4.));
        for item in &usage.affected {
            list = list.child(
                text(format!(
                    "{} #{} · {} · {} · {} bytes",
                    item.project, item.run_number, item.name, item.version_id, item.bytes
                ))
                .text_size(px(11.5))
                .text_color(palette::text_secondary()),
            );
        }
        let summary = format!(
            "{} · {} bytes to free",
            versions(usage.affected.len(), ""),
            usage.savings()
        );
        content = content
            .child(card_divider())
            .child(setting_row(
                "Cleanup preview",
                summary.clone(),
                secondary_button_id("prefs-artifacts-clean", "Clean up…", move || {
                    let seen = seen.clone();
                    confirm_destructive(
                        "Delete the listed local files?",
                        format!("{summary}. Version history and checksums stay. Bruk cannot remove saved copies, delivered files or observations retained by an OpenTelemetry backend."),
                        "Delete Files",
                        move || {
                            busy.set(true);
                            message.set(None);
                            seen.clean(move |result| {
                                busy.set(false);
                                message.set(Some(match result {
                                    Ok(count) => format!("Removed {}.", versions(count, "local ")),
                                    Err(reason) => reason.to_owned(),
                                }));
                            });
                        },
                    );
                }).disabled(move || busy.get()),
            ))
            .child(scroll().max_h(px(150.)).mx(px(16.)).mb(px(12.)).child(list));
    }
    content.into_element()
}
