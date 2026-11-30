use factory_module_api::settings::{
    Field, FieldKind, SelectChoice, SettingsSchema, SettingsSection,
};

pub(crate) const EXCLUDE: &str = "shell_environment_policy.exclude";

pub(crate) fn models() -> Vec<SelectChoice> {
    [
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "gpt-6.1-terra",
        "gpt-6.1-sol",
        "gpt-6-astra",
        "gpt-6-sol",
        "gpt-6-luna",
    ]
    .map(|id| SelectChoice::new(id, id))
    .to_vec()
}

pub(crate) fn schema() -> SettingsSchema {
    let efforts =
        ["low", "medium", "high", "xhigh", "max", "ultra"].map(|e| SelectChoice::new(e, e));
    let defaults = SettingsSection::new("session", "Session defaults")
        .with_item(
            Field::new("model", "Model", FieldKind::Choice { options: models(), allow_custom: true })
                .with_default("gpt-6.2-sol")
                .with_session_option_key("model"),
        )
        .with_item(
            Field::new("reasoning_effort", "Reasoning effort", FieldKind::choice(efforts))
                .with_default("low")
                .with_session_option_key("reasoning_effort"),
        )
        .with_item(
            Field::new("fast-mode", "Fast mode", FieldKind::choice([
                SelectChoice::new("on", "On"),
                SelectChoice::new("off", "Off"),
            ]))
            .with_default("off")
            .with_session_option_key("fast-mode"),
        )
        .with_item(
            Field::new(EXCLUDE, "Hide from shell commands", FieldKind::StringList)
                .with_description("One environment variable name or pattern per line. Bruk also hides CODEX_CONFIG.")
                .with_session_option_key(EXCLUDE),
        );
    SettingsSchema::new().with_section(defaults)
}
