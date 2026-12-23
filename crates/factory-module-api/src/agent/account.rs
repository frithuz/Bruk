//! Login capabilities and the immutable account selected by the host.
use serde::{Deserialize, Serialize};

use super::{AgentDescriptor, AuthStatus};
use crate::{AgentProviderId, ModuleError};

/// Where the credentials for a method come from. Bruk shows it and uses it to
/// protect logins other apps rely on. It doesn't decide what can start work.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginOwnership {
    #[default]
    Unknown,
    Managed,
    Linked,
    Shared,
}

/// A sign-in method's guarantees. An empty declaration keeps the provider
/// compatible with single-account hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountMethod {
    pub id: String,
    #[serde(default)]
    pub independent: bool,
    #[serde(default)]
    pub ownership: LoginOwnership,
    /// Variables or secrets that could change this method's credentials.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_environment: Vec<String>,
}

impl AccountMethod {
    pub fn new(id: impl Into<String>, ownership: LoginOwnership, independent: bool) -> Self {
        Self {
            id: id.into(),
            ownership,
            independent,
            login_environment: vec![],
        }
    }

    #[must_use]
    pub fn with_login_environment(
        mut self,
        keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.login_environment
            .extend(keys.into_iter().map(Into::into));
        self
    }
}

impl AgentDescriptor {
    pub fn supports_accounts(&self) -> bool {
        self.account_methods.iter().any(|method| method.independent)
    }

    pub fn account_method(&self, id: &str) -> Option<&AccountMethod> {
        self.account_methods.iter().find(|method| method.id == id)
    }

    pub fn login_ownership(&self, auth: &AuthStatus) -> LoginOwnership {
        let AuthStatus::SignedIn {
            method_id,
            linked_login,
            shared_machine_wide,
            ..
        } = auth
        else {
            return LoginOwnership::Unknown;
        };
        if *linked_login {
            return LoginOwnership::Linked;
        }
        if *shared_machine_wide || self.capabilities.machine_wide_login {
            return LoginOwnership::Shared;
        }
        method_id
            .as_deref()
            .and_then(|id| self.account_method(id))
            .map_or(LoginOwnership::Unknown, |method| method.ownership)
    }
}

/// The ID is scoped to this host profile and provider. Upgraded accounts
/// retain their original directory, even if renamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRef {
    id: String,
    provider: AgentProviderId,
}

impl AccountRef {
    pub fn new(provider: &AgentProviderId, id: &str) -> Result<Self, ModuleError> {
        if provider.as_str() != id
            && !id.split_once(':').is_some_and(|(owner, suffix)| {
                owner == provider.as_str()
                    && suffix.len() == 32
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
        {
            return Err(ModuleError::invalid_input(
                "Invalid account for this provider.",
            ));
        }
        Ok(Self {
            id: id.to_owned(),
            provider: provider.clone(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn provider(&self) -> &AgentProviderId {
        &self.provider
    }
    pub fn is_legacy(&self) -> bool {
        self.provider.as_str() == self.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_is_validated_before_looking_up_an_account() {
        let provider = AgentProviderId::from_static("pilot");
        for id in [
            "pilot:abc",
            "other",
            "other:00000000000000000000000000000001",
            "pilot:../outside",
            "pilot:0000000000000000000000000000000A",
        ] {
            assert!(AccountRef::new(&provider, id).is_err());
        }
        assert!(AccountRef::new(&provider, "pilot").unwrap().is_legacy());
        assert!(
            !AccountRef::new(&provider, "pilot:00000000000000000000000000000001")
                .unwrap()
                .is_legacy()
        );
    }

    #[test]
    fn missing_or_shared_logins_never_grant_automation() {
        let d = AgentDescriptor::new(AgentProviderId::from_static("pilot"), "Pilot", "Pi");
        assert!(!d.supports_accounts());
        let mut auth = AuthStatus::signed_in();
        assert_eq!(d.login_ownership(&auth), LoginOwnership::Unknown);
        let d = d.with_account_method(AccountMethod::new("key", LoginOwnership::Managed, true));
        assert!(d.supports_accounts());
        assert_eq!(d.login_ownership(&auth), LoginOwnership::Unknown);
        if let AuthStatus::SignedIn { method_id, .. } = &mut auth {
            *method_id = Some("key".into());
        }
        assert_eq!(d.login_ownership(&auth), LoginOwnership::Managed);
        if let AuthStatus::SignedIn { linked_login, .. } = &mut auth {
            *linked_login = true;
        }
        assert_eq!(d.login_ownership(&auth), LoginOwnership::Linked);
    }
}
