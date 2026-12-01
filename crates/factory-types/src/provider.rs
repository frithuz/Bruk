//! Provider identity and the model options agents report.

use std::{
    collections::BTreeMap,
    sync::{PoisonError, RwLock},
};

use serde::{Deserialize, Serialize};

/// Identifies an agent (`"claude"`, `"codex"`, `"antigravity"`, or any other module's): the
/// module API's own id, so runs, chats, settings and modules name agents the same way. Saved as
/// the bare id, as the provider enum it replaced was.
pub use factory_module_api::AgentProviderId;

/// Standard SSH agent socket environment variable name.
pub const SSH_AUTH_SOCK_ENV: &str = "SSH_AUTH_SOCK";

/// The agent named where one has to be and none is: a new project's default, and an agent saved
/// before it could be anything else.
pub const DEFAULT_PROVIDER: &str = "claude";

/// [`DEFAULT_PROVIDER`] as an id.
pub fn default_provider() -> AgentProviderId {
    AgentProviderId::from_static(DEFAULT_PROVIDER)
}

/// Agents Bruk once offered and no module provides: `open_router`, removed before agents were
/// modules. Saved settings that name one fall back to [`DEFAULT_PROVIDER`], and project files
/// that name one are refused, as they were when Bruk's agents were a closed list.
pub const RETIRED_PROVIDERS: &[&str] = &["open_router"];

/// Whether `id` names an agent Bruk no longer offers ([`RETIRED_PROVIDERS`]).
pub fn is_retired_provider(id: &str) -> bool {
    RETIRED_PROVIDERS.contains(&id)
}

/// What an agent's module calls it, by agent id.
static AGENT_NAMES: RwLock<BTreeMap<String, AgentNames>> = RwLock::new(BTreeMap::new());

#[derive(Debug, Clone)]
struct AgentNames {
    name: String,
    badge: String,
}

/// Keeps the name and badge an agent's module gives it (its descriptor's `name` and
/// `short_badge`), for [`ProviderLabel`]. Blank ones are ignored.
pub fn remember_agent_names(id: &AgentProviderId, name: &str, badge: &str) {
    let (name, badge) = (name.trim(), badge.trim());
    if name.is_empty() {
        return;
    }
    let badge = if badge.is_empty() {
        badge_from_name(name)
    } else {
        badge.to_owned()
    };
    AGENT_NAMES
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            id.as_str().to_owned(),
            AgentNames {
                name: name.to_owned(),
                badge,
            },
        );
}

fn remembered(id: &str) -> Option<AgentNames> {
    AGENT_NAMES
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned()
}

/// The id with its first letter capitalised: `"codex"` reads `"Codex"`.
fn name_from_id(id: &str) -> String {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// The name's first two letters or digits, the first capitalised.
fn badge_from_name(name: &str) -> String {
    let mut letters = name.chars().filter(|c| c.is_alphanumeric());
    let mut badge = String::new();
    if let Some(first) = letters.next() {
        badge.extend(first.to_uppercase());
    }
    if let Some(second) = letters.next() {
        badge.extend(second.to_lowercase());
    }
    badge
}

/// How an agent is shown to people. Its module names it ([`remember_agent_names`]); until a
/// module has, the name is the id capitalised and the badge the name's first two letters, so an
/// agent from any module reads sensibly without Bruk knowing it in advance.
pub trait ProviderLabel {
    /// The agent's name (`"Codex"`).
    fn label(&self) -> String;
    /// One or two letters for tight spaces (`"Cx"`).
    fn badge(&self) -> String;
}

impl ProviderLabel for AgentProviderId {
    fn label(&self) -> String {
        remembered(self.as_str()).map_or_else(|| name_from_id(self.as_str()), |names| names.name)
    }

    fn badge(&self) -> String {
        remembered(self.as_str()).map_or_else(
            || badge_from_name(&name_from_id(self.as_str())),
            |names| names.badge,
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_read_as_their_module_names_them_or_by_their_id() {
        let unnamed = AgentProviderId::from_static("test-unnamed-agent");
        assert_eq!(unnamed.label(), "Test-unnamed-agent");
        assert_eq!(unnamed.badge(), "Te");

        let named = AgentProviderId::from_static("test-named-agent");
        remember_agent_names(&named, "Named", "Nd");
        assert_eq!(named.label(), "Named");
        assert_eq!(named.badge(), "Nd");
        // A blank name is ignored, and a blank badge comes from the name.
        remember_agent_names(&named, " ", "Xx");
        assert_eq!(named.label(), "Named");
        remember_agent_names(&named, "Renamed", "");
        assert_eq!(
            (named.label(), named.badge()),
            ("Renamed".to_owned(), "Re".to_owned())
        );
    }

    #[test]
    fn provider_ids_save_as_the_bare_id_the_enum_used() {
        let codex: AgentProviderId = serde_json::from_str("\"codex\"").unwrap();
        assert_eq!(codex, "codex");
        assert_eq!(serde_json::to_string(&codex).unwrap(), "\"codex\"");
        assert_eq!(default_provider(), DEFAULT_PROVIDER);
        assert!(serde_json::from_str::<AgentProviderId>("\"Codex\"").is_err());
    }
}
