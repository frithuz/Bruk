//! Reasoning effort levels as each agent's module offers them (BRUK-98).
//!
//! The levels come from the agent's check, which lists them as the agent's sessions offer them
//! (BRUK-138), or else from its settings page: the choices of the field linked to the
//! `reasoning_effort` session option, where the agent modules list the same levels. Bruk lists
//! them in the chat composer, and checks every effort a session is opened with against the page's,
//! so a level saved for another agent, or one the agent no longer offers, isn't passed on as it
//! is: it moves to the nearest level the agent offers, or, when Bruk can't tell where it falls, is
//! left to the agent's default. The session then sends the level as its own option writes it
//! (`xhigh` or `extra_high`).
//!
//! A level saved on the page stays saved when the agent stops offering it, and the page says which
//! level sessions use instead ([`unoffered_value_hints`], BRUK-158).

use std::collections::BTreeMap;

use factory_module_api::settings::{
    FieldKind, SelectChoice, SettingsItem, SettingsMap, SettingsSchema,
};
use serde_json::Value;

/// The session option a settings field sets the reasoning effort through.
pub const EFFORT_OPTION: &str = "reasoning_effort";

/// The effort levels the agent's settings page offers, in its order. Empty when the page has no
/// effort field, or the field isn't a choice.
pub fn effort_choices(schema: &SettingsSchema) -> Vec<SelectChoice> {
    effort_field_choices(schema)
        .map(|(choices, _)| choices.to_vec())
        .unwrap_or_default()
}

/// The effort field's choices, and whether it also takes values typed in.
pub(crate) fn effort_field_choices(schema: &SettingsSchema) -> Option<(&[SelectChoice], bool)> {
    schema
        .fields()
        .find(|field| field.session_option_key.as_deref() == Some(EFFORT_OPTION))
        .and_then(|field| match &field.kind {
            FieldKind::Choice {
                options,
                allow_custom,
            } => Some((options.as_slice(), *allow_custom)),
            _ => None,
        })
}

/// How an effort level fits the levels an agent offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortFit {
    /// The agent offers it (perhaps written another way: `High`, or `xhigh` for `extra_high`),
    /// as the agent writes it.
    Offered(String),
    /// The agent doesn't offer it; this is the nearest level it does.
    Nearest(String),
    /// The agent doesn't offer it, and Bruk can't tell which of its levels is nearest.
    Unknown,
}

/// Fits `wanted` to `choices`. A level the agent doesn't offer moves to the one nearest it
/// among the levels agents use (`minimal` up to `ultra`), the lower of two equally near.
pub fn fit_effort(choices: &[SelectChoice], wanted: &str) -> EffortFit {
    let wanted = wanted.trim();
    if let Some(choice) = choices
        .iter()
        .find(|choice| choice.value.eq_ignore_ascii_case(wanted))
    {
        return EffortFit::Offered(choice.value.clone());
    }
    let Some(target) = rank(wanted) else {
        return EffortFit::Unknown;
    };
    choices
        .iter()
        .filter_map(|choice| Some((rank(&choice.value)?, choice)))
        .min_by_key(|(rank, _)| (rank.abs_diff(target), *rank))
        .map_or(EffortFit::Unknown, |(rank, choice)| {
            if rank == target {
                EffortFit::Offered(choice.value.clone())
            } else {
                EffortFit::Nearest(choice.value.clone())
            }
        })
}

/// Where a level falls among the levels agents use, lowest first: `None` for one Bruk doesn't
/// know (Claude's `default`, say).
fn rank(level: &str) -> Option<u8> {
    match level.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "none" | "minimal" => Some(0),
        "low" => Some(1),
        "medium" => Some(2),
        "high" => Some(3),
        "xhigh" | "extra_high" => Some(4),
        "max" => Some(5),
        "ultra" => Some(6),
        _ => None,
    }
}

/// What sessions use in place of each value saved on an agent's settings page that its field no
/// longer offers, by field id, for the page to show under the field (BRUK-158). Saving the page
/// keeps such a value until people pick another, since the lists can change under it (the effort
/// levels a sign-in brings, say) and change back. Only choices that take no typed-in values and set
/// a session option have one: for the `reasoning_effort` one, sessions use the level
/// [`fit_effort`] picks, or the agent's default when Bruk can't place it; for the others, the
/// agent's default, since it won't take a value it doesn't offer. Hidden fields have none.
pub fn unoffered_value_hints(
    schema: &SettingsSchema,
    values: &SettingsMap,
    agent_name: &str,
) -> BTreeMap<String, String> {
    let resolved = schema.resolve(values);
    let agent_default = format!("{agent_name}\u{2019}s default");
    schema
        .items()
        .filter(|item| SettingsSchema::is_visible(item, &resolved))
        .filter_map(|item| {
            let SettingsItem::Field(field) = item else {
                return None;
            };
            let FieldKind::Choice {
                options,
                allow_custom: false,
            } = &field.kind
            else {
                return None;
            };
            let key = field.session_option_key.as_deref()?;
            let saved = values.get(&field.id).and_then(Value::as_str)?;
            if options.iter().any(|option| option.value == saved) {
                return None;
            }
            let fitted = if key == EFFORT_OPTION {
                fit_effort(options, saved)
            } else {
                EffortFit::Unknown
            };
            let instead = match fitted {
                EffortFit::Offered(level) | EffortFit::Nearest(level) => format!("`{level}`"),
                EffortFit::Unknown => agent_default.clone(),
            };
            Some((
                field.id.clone(),
                format!("`{saved}` isn\u{2019}t offered now; sessions use {instead}"),
            ))
        })
        .collect()
}

/// Fits the effort a session is to open with to what the agent offers. Returns the effort to
/// use and, when it isn't the one asked for, the warning that says so.
pub(crate) fn fit_session_effort(
    agent_name: &str,
    choices: &[SelectChoice],
    wanted: String,
) -> (Option<String>, Option<String>) {
    match fit_effort(choices, &wanted) {
        EffortFit::Offered(level) => (Some(level), None),
        EffortFit::Nearest(level) => {
            let warning = format!(
                "{agent_name} doesn't offer the `{wanted}` effort level, so this session uses `{level}`, the nearest one it does."
            );
            (Some(level), Some(warning))
        }
        EffortFit::Unknown => (
            None,
            Some(format!(
                "{agent_name} doesn't offer the `{wanted}` effort level, so this session uses its default effort."
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::settings::{Field, FieldCondition, SettingsSection};
    use serde_json::json;

    use super::*;

    fn choices(values: &[&str]) -> Vec<SelectChoice> {
        values
            .iter()
            .map(|value| SelectChoice::new(*value, *value))
            .collect()
    }

    #[test]
    fn the_levels_are_the_choices_of_the_field_that_sets_the_effort() {
        let schema = SettingsSchema::new().with_section(
            SettingsSection::new("defaults", "Defaults")
                .with_item(
                    Field::new("model", "Model", FieldKind::choice(choices(&["a", "b"])))
                        .with_session_option_key("model"),
                )
                .with_item(
                    Field::new(
                        "thinking_level",
                        "Thinking level",
                        FieldKind::choice(choices(&["low", "medium", "high"])),
                    )
                    .with_session_option_key(EFFORT_OPTION),
                ),
        );
        let levels: Vec<String> = effort_choices(&schema)
            .into_iter()
            .map(|choice| choice.value)
            .collect();
        assert_eq!(levels, ["low", "medium", "high"]);

        let free_text = SettingsSchema::new().with_section(
            SettingsSection::new("defaults", "Defaults").with_item(
                Field::new("effort", "Effort", FieldKind::text())
                    .with_session_option_key(EFFORT_OPTION),
            ),
        );
        assert!(effort_choices(&free_text).is_empty());
        assert!(effort_choices(&SettingsSchema::new()).is_empty());
    }

    #[test]
    fn a_level_the_agent_doesnt_offer_moves_to_the_nearest_one_it_does() {
        let codex = choices(&["low", "medium", "high", "xhigh", "max", "ultra"]);
        let antigravity = choices(&["low", "medium", "high", "extra_high"]);
        let claude = choices(&["default", "low", "medium", "high", "xhigh", "max"]);

        assert_eq!(
            fit_effort(&codex, "high"),
            EffortFit::Offered("high".into())
        );
        assert_eq!(
            fit_effort(&codex, " High "),
            EffortFit::Offered("high".into())
        );
        assert_eq!(
            fit_effort(&codex, "minimal"),
            EffortFit::Nearest("low".into())
        );
        assert_eq!(
            fit_effort(&claude, "default"),
            EffortFit::Offered("default".into())
        );
        assert_eq!(
            fit_effort(&claude, "ultra"),
            EffortFit::Nearest("max".into())
        );
        // The same level by another name.
        assert_eq!(
            fit_effort(&antigravity, "xhigh"),
            EffortFit::Offered("extra_high".into())
        );
        assert_eq!(
            fit_effort(&antigravity, "max"),
            EffortFit::Nearest("extra_high".into())
        );
        // Equally near: the lower one.
        assert_eq!(
            fit_effort(&choices(&["low", "high"]), "medium"),
            EffortFit::Nearest("low".into())
        );
    }

    #[test]
    fn a_level_bruk_cant_place_is_left_to_the_agent() {
        let codex = choices(&["low", "medium", "high"]);
        assert_eq!(fit_effort(&codex, "turbo"), EffortFit::Unknown);
        assert_eq!(
            fit_effort(&choices(&["default"]), "high"),
            EffortFit::Unknown
        );
        assert_eq!(fit_effort(&[], "high"), EffortFit::Unknown);

        let (effort, warning) = fit_session_effort("Codex", &codex, "turbo".to_owned());
        assert_eq!(effort, None);
        assert_eq!(
            warning.as_deref(),
            Some(
                "Codex doesn't offer the `turbo` effort level, so this session uses its default effort."
            )
        );
        let (effort, warning) = fit_session_effort("Codex", &codex, "minimal".to_owned());
        assert_eq!(effort.as_deref(), Some("low"));
        assert_eq!(
            warning.as_deref(),
            Some(
                "Codex doesn't offer the `minimal` effort level, so this session uses `low`, the nearest one it does."
            )
        );
        assert_eq!(
            fit_session_effort("Codex", &codex, "medium".to_owned()),
            (Some("medium".to_owned()), None)
        );
    }

    #[test]
    fn a_saved_value_the_page_no_longer_offers_says_what_sessions_use_instead() {
        let pick = |id: &str, label: &str, values: &[&str]| {
            Field::new(
                id,
                label,
                FieldKind::choice(values.iter().map(|value| SelectChoice::new(*value, *value))),
            )
        };
        let schema = SettingsSchema::new().with_section(
            SettingsSection::new("defaults", "Defaults")
                .with_item(
                    Field::new(
                        "model",
                        "Model",
                        FieldKind::Choice {
                            options: choices(&["gemini-4-neon"]),
                            allow_custom: true,
                        },
                    )
                    .with_session_option_key("model"),
                )
                // Antigravity's thinking levels with a Google login.
                .with_item(
                    pick(
                        "thinking_level",
                        "Thinking level",
                        &["low", "medium", "high", "xhigh", "max"],
                    )
                    .with_session_option_key(EFFORT_OPTION),
                )
                .with_item(
                    pick("fast", "Fast mode", &["on", "off"]).with_session_option_key("fast"),
                )
                .with_item(pick("region", "Region", &["us", "eu"]))
                .with_item(Field::new("advanced", "Advanced", FieldKind::Bool))
                .with_item(
                    pick("tier", "Tier", &["standard", "priority"])
                        .with_session_option_key("tier")
                        .with_visible_when(FieldCondition::equals("advanced", true)),
                ),
        );
        let hints = |values: serde_json::Value| -> Vec<(String, String)> {
            let values: SettingsMap = serde_json::from_value(values).unwrap();
            unoffered_value_hints(&schema, &values, "Antigravity")
                .into_iter()
                .collect()
        };

        // Antigravity's old `extra_high` is a Google login's `xhigh`; a level Bruk can't place, and
        // any other choice the agent won't take, go to the agent's default.
        assert_eq!(
            hints(json!({
                "model": "gemini-9-custom",
                "thinking_level": "extra_high",
                "fast": "auto",
                "region": "ap",
                "tier": "flex",
            })),
            [
                (
                    "fast".to_owned(),
                    "`auto` isn\u{2019}t offered now; sessions use Antigravity\u{2019}s default"
                        .to_owned()
                ),
                (
                    "thinking_level".to_owned(),
                    "`extra_high` isn\u{2019}t offered now; sessions use `xhigh`".to_owned()
                ),
            ]
        );
        assert_eq!(
            hints(json!({"thinking_level": "ultra", "advanced": true, "tier": "flex"})),
            [
                (
                    "thinking_level".to_owned(),
                    "`ultra` isn\u{2019}t offered now; sessions use `max`".to_owned()
                ),
                (
                    "tier".to_owned(),
                    "`flex` isn\u{2019}t offered now; sessions use Antigravity\u{2019}s default"
                        .to_owned()
                ),
            ]
        );
        assert_eq!(
            hints(json!({"thinking_level": "turbo"})),
            [(
                "thinking_level".to_owned(),
                "`turbo` isn\u{2019}t offered now; sessions use Antigravity\u{2019}s default"
                    .to_owned()
            )]
        );
        // Offered values, and nothing saved, have none.
        assert!(hints(json!({"thinking_level": "xhigh", "fast": "on"})).is_empty());
        assert!(hints(json!({})).is_empty());
    }
}
