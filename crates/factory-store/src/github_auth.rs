//! The GitHub sign-in pull requests are opened with (Project Settings › General › Pull requests).

use factory_github::GitHubAuth;
use factory_secrets::{CancellationToken, SecretId, SecretRedactor, SecretResolver};
use factory_types::IssueSourceAuthMode;
use secrecy::ExposeSecret;

pub(crate) fn resolve_github_auth_off_thread(
    mode: IssueSourceAuthMode,
    pat_secret_id: Option<&SecretId>,
    resolver: &SecretResolver,
) -> Result<(GitHubAuth, SecretRedactor), String> {
    match mode {
        IssueSourceAuthMode::GitHubCli => Ok((GitHubAuth::GitHubCli, SecretRedactor::empty())),
        IssueSourceAuthMode::PersonalToken => {
            let Some(secret_id) = pat_secret_id else {
                return Err(
                    "No personal access token is selected for this project. Select or add a token in Project Settings, or switch to GitHub CLI."
                        .to_owned(),
                );
            };
            let cancel = CancellationToken::new();
            let secret = resolver
                .resolve_internal(secret_id, &cancel)
                .map_err(|failure| failure.to_problem(None).reason)?;
            let raw = secret.expose_secret().to_owned();
            if raw.trim().is_empty() {
                return Err(
                    "The selected GitHub personal access token is empty. Replace it in Settings › Secrets."
                        .to_owned(),
                );
            }
            let redactor = SecretRedactor::from_secrets([("internal", &secret)]);
            Ok((GitHubAuth::PersonalToken(raw), redactor))
        }
    }
}
