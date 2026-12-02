//! The OpenRouter key a call uses, read from Bruk's secrets when it's needed and never kept.

use factory_module_api::{ModuleContext, ModuleError, secret::SecretString};

/// Why a picked key can't be used.
#[derive(Debug)]
pub(crate) enum KeyError {
    /// No secret has the reference any more: it was deleted from Preferences › Secrets.
    Deleted,
    Empty,
    /// Bruk couldn't read it (the Keychain refused, say).
    Unreadable(ModuleError),
}

impl KeyError {
    pub(crate) fn into_module_error(self) -> ModuleError {
        match self {
            Self::Deleted => ModuleError::invalid_input(
                "The OpenRouter key that was picked is no longer in Preferences › Secrets. Pick another under Preferences › Modules › OpenRouter.",
            ),
            Self::Empty => ModuleError::invalid_input(
                "The OpenRouter key that was picked is empty. Replace it in Preferences › Secrets.",
            ),
            Self::Unreadable(err) => err,
        }
    }
}

/// The secret picked as `reference`.
pub(crate) fn read_picked(ctx: &ModuleContext, reference: &str) -> Result<SecretString, KeyError> {
    match ctx.secrets().get_picked(reference) {
        Ok(Some(key)) if key.expose().trim().is_empty() => Err(KeyError::Empty),
        Ok(Some(key)) => Ok(key),
        Ok(None) => Err(KeyError::Deleted),
        Err(err) => Err(KeyError::Unreadable(err)),
    }
}
