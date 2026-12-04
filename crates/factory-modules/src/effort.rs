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

use factory_module_api::settings::{FieldKind, SelectChoice, SettingsSchema};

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
    use factory_module_api::settings::{Field, SettingsSection};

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
}
