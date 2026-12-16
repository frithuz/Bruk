//! Project-local account policy, independent of workflow and agent files.
use std::collections::BTreeSet;

use factory_config::{AppPreferences, ProjectSettings};
use factory_store as store;
use factory_types::AgentProviderId;
use factory_ui_common::controls::choice_select;
use factory_ui_kit::palette;
use nsh_base::SelectItem;
use nsh_core::prelude::*;

use super::{card_divider, checkbox_line, grouped_card, setting_row, static_row};

pub(super) fn settings() -> View {
    let settings = store::active_project_settings();
    let prefs = store::preferences();
    // Keep providers with removed accounts visible so their defaults and
    // restrictions can still be repaired while the module is off.
    let providers: BTreeSet<_> = prefs
        .agent_accounts()
        .into_iter()
        .map(|a| &a.provider)
        .chain(settings.account_defaults.keys())
        .chain(settings.approved_accounts.keys())
        .collect();
    let mut card = grouped_card("Available accounts");
    if !providers.iter().any(|p| {
        store::agent_selectable(p)
            && prefs
                .agent_accounts()
                .into_iter()
                .any(|a| &a.provider == *p)
    }) {
        card = card.child(card_divider()).child(static_row(
            "Agents",
            "None added yet · Add one in Settings".to_owned(),
            false,
        ));
    }
    for provider in providers {
        card = card
            .child(card_divider())
            .child(policy(&settings, &prefs, provider));
    }
    card
}

fn policy(settings: &ProjectSettings, prefs: &AppPreferences, provider: &AgentProviderId) -> View {
    let label = store::agent_label(provider);
    let enabled = store::agent_selectable(provider);
    let approved = settings.approved_accounts.get(provider);
    let selected = settings.account_defaults.get(provider);
    let inherited = prefs.agent_account_for(provider);
    let current = match selected {
        Some(id) => prefs.agent_account(id).filter(|a| &a.provider == provider),
        None => inherited,
    };
    let subtitle = match current {
        None => {
            "Account unavailable. Choose another account or repair the provider default.".to_owned()
        }
        Some(a) if !enabled => format!(
            "{} · Enable this provider in Settings › Modules.",
            a.display_name
        ),
        Some(a) if !settings.account_allowed(provider, &a.id) => {
            format!("{} needs approval for this project.", a.display_name)
        }
        Some(a) if selected.is_none() => {
            format!("{} · Inherited from Settings", prefs.agent_list_subtitle(a))
        }
        Some(a) => prefs.agent_list_subtitle(a),
    };
    let inherit = inherited.map_or_else(
        || "Inherit · Unavailable".into(),
        |a| format!("Inherit · {}", a.display_name),
    );
    let mut options = vec![SelectItem::new("", inherit)];
    for a in prefs
        .agent_accounts()
        .into_iter()
        .filter(|a| &a.provider == provider)
    {
        if enabled && settings.account_allowed(provider, &a.id) {
            options.push(SelectItem::new(a.id.clone(), a.display_name.clone()));
        }
    }
    let value = SharedString::from(selected.cloned().unwrap_or_default());
    let id = provider.clone();
    let picker = choice_select(
        format!("{label} account"),
        "Unavailable account",
        options,
        move || Some(value.clone()),
    )
    .test_id(&format!("ps-account-{}", provider.as_str()))
    .on_change(move |value: &Option<SharedString>| {
        if let Some(id_value) = value {
            store::set_project_account_default(&id, (!id_value.is_empty()).then_some(&**id_value));
        }
    });
    let id = provider.clone();
    let mut section = view()
        .child(setting_row(format!("{label} account"), subtitle, picker))
        .child(view().px(px(16.0)).pb(px(10.0)).child(checkbox_line(
            &format!("ps-restrict-{}", provider.as_str()),
            &format!("Limit {label} to approved accounts"),
            approved.is_some(),
            move || store::toggle_project_account_restriction(&id),
        )));
    if let Some(approved) = approved {
        let mut list = view().pl(px(40.0)).pr(px(16.0)).pb(px(12.0)).gap(px(4.0));
        if approved.is_empty() {
            list = list.child(
                text("Approve an account to use this provider in the project.")
                    .text_size(px(12.0))
                    .text_color(palette::text_secondary()),
            );
        }
        let ids: BTreeSet<_> = prefs
            .agent_accounts()
            .into_iter()
            .filter(|a| &a.provider == provider)
            .map(|a| &a.id)
            .chain(approved)
            .collect();
        for account in ids {
            let name = prefs
                .agent_account(account)
                .filter(|a| &a.provider == provider)
                .map_or("Removed account", |a| a.display_name.as_str());
            let id = provider.clone();
            let key = account.clone();
            list = list.child(checkbox_line(
                &format!("ps-approve-{account}"),
                name,
                approved.contains(account),
                move || store::toggle_project_account_approval(&id, &key),
            ));
        }
        section = section.child(list);
    }
    section
}
