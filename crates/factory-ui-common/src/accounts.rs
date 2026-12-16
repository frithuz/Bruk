//! Per-provider account choices for an intake or one manual start.
use factory_store::{self as store, accounts::AccountRow};
use factory_types::AgentProviderId;
use factory_ui_kit::palette;
use nsh_base::SelectItem;
use nsh_core::prelude::*;

use crate::controls::choice_select;

/// Keep "inherit" distinct from explicitly choosing the account that happens
/// to be the current default. A broken saved selection stays visible.
pub fn account_picker(
    prefix: &str,
    row: AccountRow,
    intake: bool,
    change: impl Fn(&AgentProviderId, Option<&str>) + 'static,
) -> View {
    let explicit = row.source == if intake { "Intake" } else { "Manual" };
    let selected = if explicit {
        row.id.clone().unwrap_or_default()
    } else {
        String::new()
    };
    let inherited = if explicit {
        "Inherit".to_owned()
    } else {
        format!("Inherit · {} ({})", row.name, row.source)
    };
    let mut options = vec![SelectItem::new("", inherited)];
    options.extend(
        row.options
            .into_iter()
            .map(|(id, name)| SelectItem::new(id, name)),
    );
    let mut label = format!("{} account", store::agent_label(&row.provider));
    if row.conditional {
        label.push_str(" · conditional");
    }
    if row.manual_only {
        label.push_str(" · manual only");
    }
    let value = SharedString::from(selected);
    let picker = choice_select(label.clone(), "Unavailable account", options, move || {
        Some(value.clone())
    })
    .test_id(&format!("{prefix}-account-{}", row.provider.as_str()))
    .on_change(move |value: &Option<SharedString>| {
        if let Some(value) = value {
            change(&row.provider, (!value.is_empty()).then_some(&**value));
        }
    });
    let mut field = view()
        .gap(px(4.0))
        .child(
            text(label)
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette::text_secondary()),
        )
        .child(picker);
    if let Some(problem) = row.problem.or(row.warning) {
        field = field.child(
            text(problem)
                .text_size(px(12.0))
                .text_color(palette::warning_text()),
        );
    } else if intake {
        field = field.child(
            text("Eligible for automatic starts.")
                .text_size(px(12.0))
                .text_color(palette::text_muted()),
        );
    }
    field
}
