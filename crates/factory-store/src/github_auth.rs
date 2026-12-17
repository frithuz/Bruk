//! GitHub sign-in for checking merged pull requests (Project Settings › General › Pull requests).

use std::sync::Arc;

use factory_github::GitHubAuth;
use factory_secrets::{CancellationToken, SecretId, SecretResolver};
use factory_types::IssueSourceAuthMode;
use secrecy::ExposeSecret;

/// Capture the selection before any background work. Fetching the base branch can take
/// long enough for someone to change the sign-in, revoke the token or switch profiles.
pub(crate) struct GitHubSignIn {
    mode: IssueSourceAuthMode,
    token: Option<SecretId>,
    resolver: Arc<SecretResolver>,
    generation: (u64, u64),
}

impl GitHubSignIn {
    pub(crate) fn capture(
        mode: IssueSourceAuthMode,
        token: Option<SecretId>,
        resolver: Arc<SecretResolver>,
    ) -> Self {
        let generation = (resolver.generation(), resolver.provider_generation());
        Self {
            mode,
            token,
            resolver,
            generation,
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.generation
            == (
                self.resolver.generation(),
                self.resolver.provider_generation(),
            )
    }

    /// Runs off the UI thread. A stale selection disables PR lookup.
    pub(crate) fn resolve(&self) -> Result<GitHubAuth, String> {
        const CHANGED: &str = "The GitHub sign-in changed. Check Project Settings and try again.";
        if !self.is_current() {
            return Err(CHANGED.into());
        }
        let resolver = &self.resolver;
        match self.mode {
            IssueSourceAuthMode::GitHubCli => Ok(GitHubAuth::GitHubCli),
            IssueSourceAuthMode::PersonalToken => {
                let Some(secret_id) = self.token.as_ref() else {
                    return Err("Select or add a GitHub token in Project Settings, or switch to GitHub CLI.".to_owned());
                };
                if !resolver
                    .snapshot()
                    .find_by_id(secret_id)
                    .is_some_and(|r| r.is_github_token())
                {
                    return Err("Select a GitHub token in Project Settings.".to_owned());
                }
                let cancel = CancellationToken::new();
                let secret = resolver
                    .resolve_internal(secret_id, &cancel)
                    .map_err(|failure| failure.to_problem(None).reason)?;
                if !self.is_current() {
                    return Err(CHANGED.into());
                }
                let raw = secret.expose_secret().to_owned();
                if raw.trim().is_empty() {
                    return Err(
                        "The selected GitHub token is empty. Replace it in Settings › Secrets."
                            .to_owned(),
                    );
                }
                Ok(GitHubAuth::PersonalToken(raw))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_secrets::{
        CredentialKind, InternalPurpose, MemoryStore, SecretKind, SecretRecord, SecretStore,
        SecretsMetadataSnapshot, keychain_account_key,
    };

    #[test]
    fn pull_requests_never_resolve_another_kind_or_a_retired_token() {
        let store = Arc::new(MemoryStore::new());
        let make = |credential: CredentialKind| {
            SecretRecord::new_keychain(
                credential.label(),
                SecretKind::Internal {
                    purpose: InternalPurpose::Credential { credential },
                },
                0,
            )
        };
        let token = make(CredentialKind::GitHubToken);
        let other = make(CredentialKind::ApiKey);
        for r in [&token, &other] {
            store
                .set(
                    &keychain_account_key("profile", &r.id),
                    &r.name,
                    &"fixture".to_owned().into(),
                )
                .unwrap();
        }
        let resolver = Arc::new(SecretResolver::new(
            store,
            SecretsMetadataSnapshot {
                db_instance_id: "profile".into(),
                records: vec![token.clone(), other.clone()],
                ..Default::default()
            },
        ));
        let select = |r: &SecretRecord| {
            GitHubSignIn::capture(
                IssueSourceAuthMode::PersonalToken,
                Some(r.id.clone()),
                resolver.clone(),
            )
        };
        assert!(select(&other).resolve().is_err());
        let saved = select(&token);
        resolver.bump_generation();
        assert!(saved.resolve().is_err());
        assert!(resolver.drain_last_used_updates().is_empty());
        assert!(matches!(
            select(&token).resolve(),
            Ok(GitHubAuth::PersonalToken(_))
        ));
    }
}
