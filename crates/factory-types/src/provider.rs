//! Provider identity and the model options agents report.

use serde::{Deserialize, Serialize};

/// Standard SSH agent socket environment variable name.
pub const SSH_AUTH_SOCK_ENV: &str = "SSH_AUTH_SOCK";

/// Supported AI provider families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Claude,
    Codex,
    Antigravity,
}

impl ProviderKind {
    /// The agents Bruk can run, in the order Settings and pickers list them.
    pub const ALL: &'static [ProviderKind] = &[Self::Claude, Self::Codex, Self::Antigravity];

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Claude => "Cl",
            Self::Codex => "Cx",
            Self::Antigravity => "Ag",
        }
    }

    /// Lowercase id used for account ids and UI test ids (`"claude"`, `"antigravity"`).
    pub fn slug(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn group_hint(self) -> &'static str {
        match self {
            Self::Claude | Self::Codex | Self::Antigravity => "one account",
        }
    }
}

/// One model option an agent's module reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeModelOption {
    /// Model alias or identifier the agent accepts.
    pub value: String,
    /// Concrete model ID it resolves to (e.g. `"claude-opus-5-5"`).
    pub resolved_model: String,
    /// Human-readable display name (e.g. `"Opus 5.5"`).
    pub display_name: String,
    /// Short description of the model's intended use.
    pub description: String,
}

impl ClaudeModelOption {
    /// Derives the normalized model family name (e.g. `"Opus"`, `"Fable"`, `"Sonnet"`, `"Haiku"`).
    pub fn family(&self) -> String {
        if let Some(family) = model_family_from_display_name(&self.display_name) {
            return family;
        }
        if let Some(family) = model_family_from_id(&self.resolved_model) {
            return family;
        }
        if let Some(family) = model_family_from_id(&self.value) {
            return family;
        }
        "Other".to_owned()
    }
}

/// Extracts a normalized model family name from a model identifier or alias
/// (e.g. `"claude-fable-5-2"` -> `"Fable"`, `"opus"` -> `"Opus"`,
/// `"gpt-6.2-sol"` -> `"Sol"`, `"gpt-5.3-codex"` -> `"Codex"`, `"o4-mini"` -> `"o-series"`,
/// `"gemini-4-neon-high"` -> `"Neon"`).
pub fn model_family_from_id(id: &str) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(family) = codex_model_family_from_text(trimmed) {
        return Some(family);
    }
    let without_prefix = trimmed
        .strip_prefix("claude-")
        .or_else(|| trimmed.strip_prefix("Claude-"))
        .unwrap_or(trimmed);
    for segment in without_prefix.split(['-', '_', ' ', '/']) {
        if !segment.is_empty()
            && segment.chars().all(|c| c.is_ascii_alphabetic())
            && !segment.eq_ignore_ascii_case("claude")
            && !segment.eq_ignore_ascii_case("gemini")
            && !segment.eq_ignore_ascii_case("default")
        {
            return Some(title_case_word(segment));
        }
    }
    None
}

fn model_family_from_display_name(display_name: &str) -> Option<String> {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(family) = codex_model_family_from_text(trimmed) {
        return Some(family);
    }
    for word in trimmed.split_whitespace() {
        let cleaned = word.trim_matches(|c: char| !c.is_ascii_alphabetic());
        if cleaned.is_empty()
            || cleaned.eq_ignore_ascii_case("claude")
            || cleaned.eq_ignore_ascii_case("gemini")
            || cleaned.eq_ignore_ascii_case("default")
        {
            continue;
        }
        return Some(title_case_word(cleaned));
    }
    None
}

fn codex_model_family_from_text(text: &str) -> Option<String> {
    let tokens: Vec<&str> = text
        .split(['-', '_', ' ', '/'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let first = *tokens.first()?;

    let after_provider: &[&str] = if first.eq_ignore_ascii_case("openai") {
        &tokens[1..]
    } else {
        &tokens[..]
    };
    let head = *after_provider.first()?;

    if head.eq_ignore_ascii_case("gpt") {
        for token in &after_provider[1..] {
            if token.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            if token.chars().all(|c| c.is_ascii_alphabetic()) {
                return Some(title_case_word(token));
            }
        }
        return Some("GPT".to_owned());
    }

    if head.eq_ignore_ascii_case("codex") {
        return Some("Codex".to_owned());
    }

    let mut head_chars = head.chars();
    if matches!(head_chars.next(), Some('o' | 'O')) {
        let rest = head_chars.as_str();
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return Some("o-series".to_owned());
        }
    }

    None
}

fn title_case_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => format!(
            "{}{}",
            first.to_uppercase(),
            chars.as_str().to_ascii_lowercase()
        ),
        None => String::new(),
    }
}
