use super::*;
use factory_module_api::secret::SecretString;
use factory_module_api::settings::{Notice, NoticeTone};
use factory_store::telemetry::{self, Action};
use factory_ui_common::settings_form::{
    SettingsForm, SettingsFormState, notice_banner, secondary_button,
};

fn authorization(signal: &'static str, key: Signal<String>) -> impl IntoElement {
    setting_row(
        format!("Authorization for {signal}"),
        if signal == "logs" {
            "Optional full header value. Apply a new header first, then approve workflow events for this recipient."
        } else {
            "Optional full header value. Leave blank to keep the saved value for this endpoint."
        },
        input(format!("Authorization for {signal}"))
            .masked(true)
            .test_id(&format!("prefs-otel-{signal}-key"))
            .value(move || key.get())
            .on_change(move |text: &str| {
                key.set(text.to_owned());
                if signal == "logs" {
                    telemetry::logs_header_changed();
                }
            })
            .placeholder("Bearer …")
            .w(px(220.))
            .px(px(9.))
            .py(px(6.))
            .border_1()
            .border_color(palette::field_border())
            .bg(palette::card_inset_bg())
            .rounded(px(7.)),
    )
}

pub(super) fn page() -> impl IntoElement {
    let privacy = Notice::new(
        "telemetry-privacy",
        NoticeTone::Info,
        "Bruk does not collect any app telemetry.",
        "These settings and modules let you or your organization collect OpenTelemetry data for your own use. Delivery is off by default.",
    );
    scroll().flex_1().child(
        view()
            .p(px(22.0))
            .gap(px(16.0))
            .child(notice_banner(&privacy, "prefs-telemetry-privacy"))
            .child(dynamic(exporters))
            .child(opentelemetry()),
    )
}

/// Connection setup belongs to the module. Signal approvals stay in Bruk's editor.
fn exporters() -> Option<View> {
    let page = store::modules_page();
    let mut card = grouped_card("Exporters");
    let mut any = false;
    for module in &page.modules {
        let Some(entry) = SettingsEntry::for_module(&page, module) else {
            continue;
        };
        if entry.section != PreferencesTab::Telemetry {
            continue;
        }
        any = true;
        let status = if module.enabled { "On" } else { "Off" };
        let label = if module.enabled {
            "Settings…"
        } else {
            "Set Up…"
        };
        let action = format!("Open {} settings", entry.name);
        let test_id = format!("prefs-exporter-{}", entry.id.replace('.', "-"));
        card = card.child(card_divider()).child(setting_row(
            entry.name.clone(),
            format!("{status} · {}", entry.id),
            secondary_button(label.into(), move || entry.open())
                .accessibility_label(action)
                .test_id(&test_id),
        ));
    }
    any.then_some(card)
}

fn opentelemetry() -> impl IntoElement {
    let form = SettingsFormState::new();
    let traces = signal(String::new());
    let metrics = signal(String::new());
    let logs = signal(String::new());
    let clear = move || {
        traces.set(String::new());
        metrics.set(String::new());
        logs.set(String::new());
        form.reset()
    };
    let open = move || {
        clear();
        telemetry::perform(Action::Open)
    };
    let stop = move || {
        clear();
        telemetry::perform(Action::Stop)
    };
    dynamic(move || {
        let editor = telemetry::editor();
        let label = if editor.page.is_some() {
            "Refresh"
        } else {
            "Configure…"
        };
        let controls = view()
            .flex_row()
            .gap(px(8.0))
            .child(
                secondary_button(label.into(), open)
                    .test_id("prefs-otel-open")
                    .disabled(editor.busy),
            )
            .child(secondary_button("Stop all".into(), stop).test_id("prefs-otel-stop"));
        let mut block = view().gap(px(12.0)).child(
            grouped_card("OpenTelemetry").child(card_divider()).child(setting_row(
                "External delivery",
                "Choose what to capture and approve each destination. Stop all pauses traces, metrics and workflow events without clearing your choices. Manage audit logs in Project Settings.",
                controls,
            )),
        );
        if let Some(page) = editor.page {
            block = block
                .child(
                    SettingsForm::new("prefs-otel", page.schema, page.values, form)
                        .disabled(editor.busy)
                        .on_change(telemetry::edit)
                        .on_action(move |id| match id {
                            "test-traces" => telemetry::perform(Action::Test(
                                "traces",
                                SecretString::new(traces.get_untracked()),
                            )),
                            "test-metrics" => telemetry::perform(Action::Test(
                                "metrics",
                                SecretString::new(metrics.get_untracked()),
                            )),
                            "test-logs" => telemetry::perform(Action::Test(
                                "logs",
                                SecretString::new(logs.get_untracked()),
                            )),
                            _ => {}
                        })
                        .render(),
                )
                .child(
                    grouped_card("OTLP credentials in Keychain")
                        .child(card_divider())
                        .child(authorization("traces", traces))
                        .child(card_divider())
                        .child(authorization("metrics", metrics))
                        .child(card_divider())
                        .child(authorization("logs", logs)),
                )
                .child(setting_row(
                    "Save capture and permissions",
                    "Each destination receives only what you approve here.",
                    secondary_button("Apply".into(), move || {
                        let keys = [
                            SecretString::new(traces.get_untracked()),
                            SecretString::new(metrics.get_untracked()),
                            SecretString::new(logs.get_untracked()),
                        ];
                        clear();
                        telemetry::perform(Action::Save(keys))
                    })
                    .disabled(editor.busy)
                    .test_id("prefs-otel-apply"),
                ));
        }
        if !editor.message.is_empty() {
            block = block.child(
                text(editor.message)
                    .test_id("prefs-otel-message")
                    .text_size(px(12.))
                    .text_color(palette::text_secondary()),
            )
        }
        block
    })
}
