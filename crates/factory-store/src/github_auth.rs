//! GitHub sign-in for checking merged pull requests (Project Settings › General › Pull requests).

use factory_github::GitHubAuth;
use factory_secrets::{CancellationToken, SecretId, SecretResolver};
use factory_types::IssueSourceAuthMode;
use secrecy::ExposeSecret;

pub(crate) fn resolve_github_auth_off_thread(
    mode: IssueSourceAuthMode,
    pat_secret_id: Option<&SecretId>,
    resolver: &SecretResolver,
) -> Result<GitHubAuth, String> {
    match mode {
        IssueSourceAuthMode::GitHubCli => Ok(GitHubAuth::GitHubCli),
        IssueSourceAuthMode::PersonalToken => {
            let Some(secret_id) = pat_secret_id else {
                return Err(
                    "No personal access token is selected for this project. Select or add a token in Project Settings, or switch to GitHub CLI."
                        .to_owned(),
                );
            };
            let generation = resolver.generation();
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
            if resolver.generation() != generation {
                return Err(
                    "The GitHub token changed. Check Project Settings and try again.".to_owned(),
                );
            }
            let raw = secret.expose_secret().to_owned();
            if raw.trim().is_empty() {
                return Err(
                    "The selected GitHub personal access token is empty. Replace it in Settings › Secrets."
                        .to_owned(),
                );
            }
            Ok(GitHubAuth::PersonalToken(raw))
        }
    }
}
