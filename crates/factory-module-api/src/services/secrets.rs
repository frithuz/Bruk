//! Secrets a module keeps between runs, such as an API key someone typed into its sign-in form.

use crate::{ModuleError, secret::SecretString};

/// The longest name a secret can have.
pub const MAX_SECRET_NAME_LEN: usize = 64;

/// Secrets the module keeps, apart from every other module's, where Bruk keeps its own: in the
/// Keychain.
///
/// Each secret has a name of the module's choosing (`"anthropic-api-key"`), which only it sees:
/// lowercase letters, digits, `.`, `-` and `_` ([`check_secret_name`]). The host removes every
/// value the module keeps or reads from what it logs and reports, as it does a session's secrets.
/// The Keychain can be slow, or ask people first, so call these from the worker threads Bruk calls
/// the module on.
pub trait SecretsService: Send + Sync {
    /// The secret called `name`, or `None` when the module keeps none by that name.
    fn get(&self, name: &str) -> Result<Option<SecretString>, ModuleError>;

    /// Keeps `value` as the secret called `name`, replacing the one there was. `label` names it
    /// for people (`"Claude API key"`), in Keychain Access.
    fn set(&self, name: &str, label: &str, value: &SecretString) -> Result<(), ModuleError>;

    /// Forgets the secret called `name`. Forgetting one the module doesn't keep succeeds.
    fn delete(&self, name: &str) -> Result<(), ModuleError>;
}

/// Whether `name` can name a secret: 1 to [`MAX_SECRET_NAME_LEN`] lowercase letters, digits,
/// `.`, `-` and `_`.
pub fn check_secret_name(name: &str) -> Result<(), ModuleError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_SECRET_NAME_LEN
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-_".contains(&byte)
        });
    if valid {
        Ok(())
    } else {
        Err(ModuleError::invalid_input(format!(
            "`{name}` can't name a secret: use 1 to {MAX_SECRET_NAME_LEN} lowercase letters, digits, `.`, `-` and `_`"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_names_are_short_and_plain() {
        for name in ["anthropic-api-key", "a", "key.v2_b"] {
            assert!(check_secret_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "API_KEY",
            "a b",
            "../x",
            "key:1",
            &"k".repeat(MAX_SECRET_NAME_LEN + 1),
        ] {
            assert!(check_secret_name(name).is_err(), "{name}");
        }
    }
}
