//! A provider handles the value. Only the host chooses a binding's origin.
use crate::{KEYCHAIN_MODULE, KEYCHAIN_STORE};
use factory_module_api::secret_provider::*;
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};

pub trait ProviderRegistry: Send + Sync {
    fn providers(&self) -> Vec<(String, String)>;
    fn provider(&self, module: &str) -> Option<Arc<dyn SecretProvider>>;
    fn generation(&self) -> u64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretOrigin {
    Managed,
    Linked,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretBinding {
    pub module: String,
    pub store: String,
    pub reference: String,
    pub item_id: Option<String>,
    pub store_label: String,
    pub item_label: String,
    pub origin: SecretOrigin,
}

impl fmt::Debug for SecretBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretBinding")
            .field("module", &self.module)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl SecretBinding {
    pub fn keychain(id: &str) -> Self {
        Self {
            module: KEYCHAIN_MODULE.into(),
            store: KEYCHAIN_STORE.into(),
            reference: id.into(),
            item_id: Some(id.into()),
            store_label: "Keychain".into(),
            item_label: "Bruk".into(),
            origin: SecretOrigin::Managed,
        }
    }
    pub fn is_keychain(&self) -> bool {
        self.module == KEYCHAIN_MODULE
    }
    pub fn same_item(&self, other: &Self) -> bool {
        self.module == other.module
            && self.store == other.store
            && (self.reference == other.reference
                || self.item_id.is_some() && self.item_id == other.item_id)
    }
    pub fn validate(&self, id: &str) -> Result<(), String> {
        if factory_module_api::ModuleId::new(self.module.as_str()).is_err()
            || self.store.is_empty()
            || self.store.len() > 256
            || !self
                .store
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
            || self.store_label.trim().is_empty()
            || self.store_label.len() > 512
            || self.store_label.contains(char::is_control)
            || (self.is_keychain()
                && (self.store != KEYCHAIN_STORE
                    || self.origin != SecretOrigin::Managed
                    || self.reference != id
                    || self.item_id.as_deref() != Some(id)))
        {
            return Err("Invalid secret destination.".into());
        }
        Candidate {
            reference: self.reference.clone(),
            item_id: self.item_id.clone(),
            label: self.item_label.clone(),
            field: None,
        }
        .validate(false)
        .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingOutcome {
    Pending,
    Unknown,
    Failed,
}

/// A write intent. The containing record pins the provider, destination, target
/// and Bruk ID. No request body or draft is retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSecret {
    pub profile: String,
    pub operation_id: String,
    pub kind: MutationKind,
    pub item_key: String,
    pub revision: u64,
    pub outcome: PendingOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    pub module: String,
    pub module_label: String,
    pub store: Store,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Selection {
    pub(crate) destination: Destination,
    pub(crate) candidate: Candidate,
    pub(crate) profile: String,
    pub(crate) generation: (u64, u64),
    pub(crate) cancel: SelectionGuard,
}

#[derive(Clone)]
pub(crate) struct SelectionGuard(pub Arc<crate::CancellationToken>);
impl PartialEq for SelectionGuard {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for SelectionGuard {}

impl fmt::Debug for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Selection(..)")
    }
}
impl Selection {
    pub fn candidate(&self) -> &Candidate {
        &self.candidate
    }
    pub fn destination(&self) -> &Destination {
        &self.destination
    }
}

#[derive(Clone)]
pub struct SelectionPage {
    pub candidates: Vec<Selection>,
    pub next: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_valid_destinations_and_non_bearer_locators_can_be_saved() {
        let mut binding = SecretBinding::keychain("local");
        assert!(binding.validate("other").is_err());
        binding.module = "example.vault".into();
        binding.origin = SecretOrigin::Linked;
        binding.reference = "item/field".into();
        assert!(binding.validate("local").is_ok());
        for id in ["", "BadCase", "_bad", "with space", &"a".repeat(65)] {
            let mut bad = binding.clone();
            bad.module = id.into();
            assert!(bad.validate("local").is_err());
        }
        for reference in [
            "",
            "https://example.test/share",
            "BEARER xyz",
            "line\nbreak",
            &"x".repeat(MAX_REFERENCE + 1),
        ] {
            let mut bad = binding.clone();
            bad.reference = reference.into();
            assert!(bad.validate("local").is_err());
        }
        binding.store = "invalid/store".into();
        assert!(binding.validate("local").is_err());
    }
}
