//! Validated identifiers for modules and the things they contribute.

use std::{borrow::Borrow, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// The longest identifier allowed, in bytes.
pub const MAX_ID_LEN: usize = 64;

/// Why a string isn't a valid identifier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum IdError {
    #[error("an id can't be empty")]
    Empty,
    #[error("`{id}` is longer than {max} characters")]
    TooLong { id: String, max: usize },
    #[error("`{id}` has to start with a lowercase letter or a digit")]
    BadStart { id: String },
    #[error("`{id}` contains {found:?}; ids use lowercase letters, digits, '.', '-' and '_'")]
    BadCharacter { id: String, found: char },
}

fn validate(id: &str) -> Result<(), IdError> {
    let Some(first) = id.chars().next() else {
        return Err(IdError::Empty);
    };
    if id.len() > MAX_ID_LEN {
        return Err(IdError::TooLong {
            id: id.to_owned(),
            max: MAX_ID_LEN,
        });
    }
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(IdError::BadStart { id: id.to_owned() });
    }
    if let Some(found) = id
        .chars()
        .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '-' | '_')))
    {
        return Err(IdError::BadCharacter {
            id: id.to_owned(),
            found,
        });
    }
    Ok(())
}

macro_rules! id_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        ///
        /// Ids are 1 to [`MAX_ID_LEN`] bytes of ASCII lowercase letters, digits, `.`, `-` and
        /// `_`, starting with a letter or a digit, so they are safe as file names. Deserializing
        /// checks the same rules.
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// Checks `id` and wraps it.
            pub fn new(id: impl Into<String>) -> Result<Self, IdError> {
                let id = id.into();
                validate(&id)?;
                Ok(Self(id))
            }

            /// Wraps an id written in the source, such as a built-in module's.
            ///
            /// # Panics
            ///
            /// If `id` isn't a valid id.
            pub fn from_static(id: &'static str) -> Self {
                match Self::new(id) {
                    Ok(id) => id,
                    Err(err) => panic!("invalid {}: {err}", stringify!($name)),
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_string(self) -> String {
                self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }
    };
}

id_type! {
    /// Identifies a module, such as `bruk.claude`. The host keeps the module's files under
    /// `<Bruk home>/modules/<id>/`, its settings under this id, and logs under
    /// `bruk::module::<id>`.
    ModuleId
}

id_type! {
    /// Identifies an agent provider, such as `claude`, `codex` or `antigravity`. Unique across
    /// every loaded module; runs, chats and settings refer to agents by it.
    AgentProviderId
}

id_type! {
    /// Identifies an issue source (`issues.backend`), such as `github`. Unique across every
    /// loaded module; a project's settings refer to the issue source it takes its work from by it.
    IssueSourceId
}

id_type! {
    /// Identifies a workflow step type (`step.type`) within its module, such as `post`. A
    /// workflow names the step type as `<module id>/<step type id>`
    /// ([`step_type_uses`](crate::steps::step_type_uses)), so two modules may use the same id.
    StepTypeId
}

id_type! {
    /// Identifies a theme within a module. Bruk stores it as `<module id>/<theme id>`.
    ThemeId
}

id_type! {
    /// Identifies a command (`command`) within its module, such as `sync-status`. Bruk names it
    /// `<module id>/<command id>` ([`command_ref`](crate::commands::command_ref)), so two
    /// modules may use the same id.
    CommandId
}

id_type! {
    /// Identifies a toolbar item (`toolbar.item`) within its module.
    ToolbarItemId
}

id_type! {
    /// Identifies a status bar item (`statusbar.item`) within its module.
    StatusBarItemId
}

id_type! {
    /// Identifies a view (a [`ViewDocument`](crate::views::ViewDocument) the module draws) within
    /// its module. Bruk names it `<module id>/<view id>` ([`view_ref`](crate::views::view_ref)),
    /// so two modules may use the same id.
    ViewId
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_lowercase_dotted_ids() {
        for id in ["bruk.claude", "codex", "acme-tools_2", "0day"] {
            assert_eq!(ModuleId::new(id).unwrap().as_str(), id);
        }
    }

    #[test]
    fn rejects_ids_that_are_not_safe_file_names() {
        assert_eq!(ModuleId::new(""), Err(IdError::Empty));
        assert!(matches!(
            ModuleId::new("Claude"),
            Err(IdError::BadStart { .. })
        ));
        assert!(matches!(
            ModuleId::new(".hidden"),
            Err(IdError::BadStart { .. })
        ));
        assert!(matches!(ModuleId::new("-x"), Err(IdError::BadStart { .. })));
        assert!(matches!(
            ModuleId::new("a/b"),
            Err(IdError::BadCharacter { found: '/', .. })
        ));
        assert!(matches!(
            AgentProviderId::new("my agent"),
            Err(IdError::BadCharacter { found: ' ', .. })
        ));
        assert!(matches!(
            ModuleId::new("a".repeat(MAX_ID_LEN + 1)),
            Err(IdError::TooLong { .. })
        ));
        assert!(ModuleId::new("a".repeat(MAX_ID_LEN)).is_ok());
    }

    #[test]
    fn deserializing_checks_the_rules() {
        let ok: ModuleId = serde_json::from_str("\"bruk.codex\"").unwrap();
        assert_eq!(ok, "bruk.codex");
        assert!(serde_json::from_str::<ModuleId>("\"Bruk\"").is_err());
        assert_eq!(serde_json::to_string(&ok).unwrap(), "\"bruk.codex\"");
    }

    #[test]
    #[should_panic(expected = "invalid AgentProviderId")]
    fn from_static_panics_on_bad_ids() {
        let _ = AgentProviderId::from_static("Not OK");
    }
}
