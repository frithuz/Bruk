//! What an agent's sessions offer to choose from (BRUK-138): the models and reasoning effort
//! levels a new session's config options list.
//!
//! An agent module's check reads them, once the agent is signed in, from a session it opens in an
//! empty folder for nothing else ([`SessionChoices::read`]), and keeps them in the module's data
//! folder. The check reports what is kept, and the agent's settings page offers it, so the
//! module's own fixed lists only stand in until the first check that opens a session. A check
//! that can't (the agent is signed out, or offline) leaves what an earlier one kept.

use std::{fs, path::PathBuf};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, agent::SessionConfigOption, services::StorageError,
    settings::SelectChoice,
};
use serde::{Deserialize, Serialize};

use crate::{
    client::{AcpConnection, EFFORT_OPTION_IDS, find_option},
    fsutil,
};

/// The file in the module's data folder that keeps what the checks read.
const CHOICES_FILE: &str = "session-choices.json";

/// The empty folder in the module's data folder that a check's session opens in.
const CHECK_DIR: &str = "session-check";

/// The models and reasoning effort levels an agent's sessions offer, in the agent's order and
/// written as it writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionChoices {
    /// The model option's choices: the option `model`, or else the first in the `model`
    /// category.
    #[serde(default)]
    pub models: Vec<SelectChoice>,
    /// The effort option's choices: one of [`EFFORT_OPTION_IDS`], or else the first option in the
    /// `thought_level` category.
    #[serde(default)]
    pub efforts: Vec<SelectChoice>,
}

impl SessionChoices {
    pub fn new(models: Vec<SelectChoice>, efforts: Vec<SelectChoice>) -> Self {
        Self { models, efforts }
    }

    /// What a session's `options` offer.
    pub fn from_options(options: &[SessionConfigOption]) -> Self {
        let choices = |ids: &[&str], category: &str| {
            find_option(options, ids, category)
                .map(|option| option.choices.clone())
                .unwrap_or_default()
        };
        Self {
            models: choices(&["model"], "model"),
            efforts: choices(EFFORT_OPTION_IDS, "thought_level"),
        }
    }

    /// Neither models nor effort levels.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty() && self.efforts.is_empty()
    }

    /// The models, or `fixed`'s while no check has read any.
    pub fn models_or(&self, fixed: impl FnOnce() -> Vec<SelectChoice>) -> Vec<SelectChoice> {
        if self.models.is_empty() {
            fixed()
        } else {
            self.models.clone()
        }
    }

    /// The effort levels, or `fixed`'s while no check has read any.
    pub fn efforts_or(&self, fixed: impl FnOnce() -> Vec<SelectChoice>) -> Vec<SelectChoice> {
        if self.efforts.is_empty() {
            fixed()
        } else {
            self.efforts.clone()
        }
    }

    /// For a check of a signed-in agent: reads what a session on `connection` offers, opened in
    /// an empty folder of the module's ([`AcpConnection::session_choices`]), and keeps it
    /// ([`keep`](Self::keep)). Returns what is kept now; when no session opens, it logs why and
    /// returns what earlier checks kept.
    pub fn read(ctx: &ModuleContext, connection: &AcpConnection, cancel: &CancelToken) -> Self {
        let read = || -> Result<Self, ModuleError> {
            let dir = ctx.storage().data_dir()?.join(CHECK_DIR);
            fs::create_dir_all(&dir).map_err(fsutil::io_error)?;
            let offered = connection.session_choices(&dir, cancel)?;
            Ok(offered.keep(ctx)?)
        };
        read().unwrap_or_else(|err| {
            ctx.log().warn(
                "check",
                &format!("couldn't read the models and effort levels a session offers: {err}"),
            );
            Self::kept(ctx)
        })
    }

    /// What the module's checks have kept: nothing before the first that opened a session.
    pub fn kept(ctx: &ModuleContext) -> Self {
        file(ctx)
            .ok()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Keeps these for the module's next checks and its settings page. A list the session didn't
    /// offer (it has no effort option, say) leaves the one kept before. Returns what is kept now.
    pub fn keep(&self, ctx: &ModuleContext) -> Result<Self, StorageError> {
        let before = Self::kept(ctx);
        let or_before = |now: &[SelectChoice], before: Vec<SelectChoice>| {
            if now.is_empty() { before } else { now.to_vec() }
        };
        let kept = Self {
            models: or_before(&self.models, before.models.clone()),
            efforts: or_before(&self.efforts, before.efforts.clone()),
        };
        if kept != before {
            let bytes = serde_json::to_vec_pretty(&kept).map_err(|err| StorageError::Io {
                message: err.to_string(),
            })?;
            fsutil::write_atomically(&file(ctx)?, &bytes)?;
        }
        Ok(kept)
    }
}

fn file(ctx: &ModuleContext) -> Result<PathBuf, StorageError> {
    Ok(ctx.storage().data_dir()?.join(CHOICES_FILE))
}

#[cfg(test)]
mod tests {
    use factory_module_api::{ModuleId, testing::TestHost};

    use super::*;

    fn choices(values: &[&str]) -> Vec<SelectChoice> {
        values
            .iter()
            .map(|value| SelectChoice::new(*value, *value))
            .collect()
    }

    fn option(id: &str, category: Option<&str>, values: &[&str]) -> SessionConfigOption {
        let option = SessionConfigOption::new(id, id, values[0]);
        let option = match category {
            Some(category) => option.with_category(category),
            None => option,
        };
        values.iter().fold(option, |option, value| {
            option.with_choice(SelectChoice::new(*value, *value))
        })
    }

    #[test]
    fn the_model_and_effort_options_are_found_by_id_or_category() {
        let codex = [
            option("mode", Some("mode"), &["agent", "read-only"]),
            option("model", None, &["gpt-a", "gpt-b"]),
            option("reasoning_effort", None, &["low", "ultra"]),
        ];
        assert_eq!(
            SessionChoices::from_options(&codex),
            SessionChoices::new(choices(&["gpt-a", "gpt-b"]), choices(&["low", "ultra"]))
        );
        let by_category = [
            option("family", Some("model"), &["gemini-a"]),
            option("thinking", Some("thought_level"), &["low", "xhigh", "max"]),
        ];
        assert_eq!(
            SessionChoices::from_options(&by_category),
            SessionChoices::new(choices(&["gemini-a"]), choices(&["low", "xhigh", "max"]))
        );
        assert!(SessionChoices::from_options(&[option("mode", None, &["a"])]).is_empty());
    }

    #[test]
    fn what_a_check_read_is_kept_and_a_list_it_lacked_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = TestHost::new(ModuleId::from_static("bruk.test-agent"), dir.path()).context();
        assert!(SessionChoices::kept(&ctx).is_empty());
        let fixed = || choices(&["fixed"]);
        assert_eq!(SessionChoices::kept(&ctx).models_or(fixed), fixed());

        let first = SessionChoices::new(choices(&["a", "b"]), choices(&["low", "high"]));
        assert_eq!(first.keep(&ctx).unwrap(), first);
        assert_eq!(SessionChoices::kept(&ctx), first);
        assert_eq!(
            SessionChoices::kept(&ctx).models_or(fixed),
            choices(&["a", "b"])
        );

        // A session with models but no effort option keeps the levels read before.
        let second = SessionChoices::new(choices(&["c"]), Vec::new());
        let kept = SessionChoices::new(choices(&["c"]), choices(&["low", "high"]));
        assert_eq!(second.keep(&ctx).unwrap(), kept);
        assert_eq!(SessionChoices::kept(&ctx), kept);
    }
}
