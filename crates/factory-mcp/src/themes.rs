//! Shared, offline theme validation for the command line and bruk-help.
mod cli;
mod contrast;

use crate::server::Help;
use factory_module_api::ThemeId;
use factory_modules::packages::parse_theme_config;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use cli::run;

pub fn register(help: &mut Help) {
    help.add(
        "validate_theme",
        "Check inline module.json, a manifest, a themes block or one theme. Report format errors and WCAG contrast warnings without loading the module.",
        |draft: Draft| {
            if draft.json.len() > 65536 {
                return Err("Use at most 64 KiB of theme JSON.");
            }
            let mut report = validate(draft.json.as_bytes(), draft.wcag);
            // Keep even a large collection of low-contrast themes within the server's reply limit.
            report.warnings.truncate(256);
            serde_json::to_value(report).map_err(|_| "Cannot encode theme report.")
        },
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Draft {
    /// JSON source, never a file path.
    #[schemars(length(max = 65536))]
    json: String,
    /// AA by default. AAA raises the minimum for normal text.
    #[serde(default)]
    wcag: Level,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Level {
    #[default]
    Aa,
    Aaa,
}

#[derive(Serialize)]
struct Report {
    valid: bool,
    wcag: Level,
    themes: Vec<ThemeId>,
    errors: Vec<String>,
    warnings: Vec<contrast::Warning>,
    warning_count: usize,
    scope: &'static str,
}

fn validate(source: &[u8], wcag: Level) -> Report {
    let mut report = Report {
        valid: false,
        wcag,
        themes: Vec::new(),
        errors: Vec::new(),
        warnings: Vec::new(),
        warning_count: 0,
        scope: "Static theme colors only. Bruk adjusts labels at runtime. System accents, derived states and package files are unchecked.",
    };
    match parse_theme_config(source) {
        Err(error) => report.errors.push(error),
        Ok(themes) => {
            report.valid = true;
            for theme in themes {
                contrast::check(&theme, wcag, &mut report.warnings);
                report.themes.push(theme.id);
            }
            report.warning_count = report.warnings.len();
        }
    }
    report
}
