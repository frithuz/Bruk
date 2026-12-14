//! The sign-ins Bruk makes for Claude itself rather than through the adapter: an Anthropic API key,
//! kept in the Keychain, and Amazon Bedrock or Google Vertex AI, with what the settings page holds.
//!
//! claude-agent-acp 0.113.0 has no sign-in method for any of them, and the `claude` it brings has
//! no command that keeps a key, but both read them from the environment, as Claude Code does. So
//! the adapter starts with them ([`Credentials::apply`]), and its `auth/status` (`claude auth
//! status` in that environment) says whether Claude uses them. Sessions, status checks and the
//! sign-in's own check all start it the same way, so the status shows what a session gets.

use factory_acp::sign_in::claude::{API_KEY_LOGIN, BEDROCK_LOGIN, VERTEX_LOGIN};
use factory_module_api::{
    ModuleContext, ModuleError,
    agent::{AgentError, SignInRequest},
    secret::SecretString,
    services::ProcessSpec,
};

use crate::settings;

/// The secret the API key is kept as, and its name in Keychain Access.
pub(crate) const API_KEY_SECRET: &str = "anthropic-api-key";
const API_KEY_LABEL: &str = "Claude API key";

/// What removing Claude, or resetting Settings, deletes: the key, and only the key.
pub(crate) const REMOVAL_NOTE: &str = "Bruk deletes Claude's API key from this profile's Keychain or session memory. Claude's own login stays until you sign out, and Claude Code's isn't touched.";

/// The variables Claude reads its sign-in from.
pub(crate) const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";
pub(crate) const USE_BEDROCK_ENV: &str = "CLAUDE_CODE_USE_BEDROCK";
pub(crate) const USE_VERTEX_ENV: &str = "CLAUDE_CODE_USE_VERTEX";
pub(crate) const USE_FOUNDRY_ENV: &str = "CLAUDE_CODE_USE_FOUNDRY";
pub(crate) const AWS_REGION_ENV: &str = "AWS_REGION";
pub(crate) const AWS_PROFILE_ENV: &str = "AWS_PROFILE";
pub(crate) const VERTEX_PROJECT_ENV: &str = "ANTHROPIC_VERTEX_PROJECT_ID";
pub(crate) const VERTEX_REGION_ENV: &str = "CLOUD_ML_REGION";

/// Whether `method_id` is one of the sign-ins Bruk makes itself.
pub(crate) fn is_own(method_id: &str) -> bool {
    matches!(method_id, API_KEY_LOGIN | BEDROCK_LOGIN | VERTEX_LOGIN)
}

pub(crate) fn shared(method_id: &str) -> bool {
    matches!(method_id, BEDROCK_LOGIN | VERTEX_LOGIN)
}

fn check_access(ctx: &ModuleContext, method: &str) -> Result<(), ModuleError> {
    if !ctx.host().provider_logins.allows_shared() && shared(method) {
        return Err(ModuleError::denied(
            "Open a named Bruk Dev profile to use an existing cloud login.",
        ));
    }
    Ok(())
}

/// What Claude starts with for a sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Credentials {
    /// Claude's own login, in its config folder, or none: nothing to add.
    #[default]
    ClaudeLogin,
    ApiKey(SecretString),
    Bedrock {
        region: String,
        profile: Option<String>,
    },
    Vertex {
        project: String,
        region: String,
    },
}

impl Credentials {
    /// What signing in with `request` starts Claude with: the key typed in, or the cloud settings
    /// from the settings page. Says what's missing.
    pub(crate) fn for_sign_in(
        ctx: &ModuleContext,
        request: &SignInRequest,
    ) -> Result<Self, ModuleError> {
        check_access(ctx, &request.method_id)?;
        match request.method_id.as_str() {
            API_KEY_LOGIN => request
                .secret_input
                .as_ref()
                .map(|key| key.expose().trim())
                .filter(|key| !key.is_empty())
                .map(|key| Self::ApiKey(SecretString::new(key)))
                .ok_or_else(|| {
                    ModuleError::invalid_input("Enter an Anthropic API key to sign in with one.")
                }),
            BEDROCK_LOGIN => Self::bedrock(ctx).map_err(|missing| {
                ModuleError::invalid_input(format!(
                    "Set the {missing} under Amazon Bedrock below, then sign in."
                ))
            }),
            VERTEX_LOGIN => Self::vertex(ctx).map_err(|missing| {
                ModuleError::invalid_input(format!(
                    "Set the {missing} under Google Vertex AI below, then sign in."
                ))
            }),
            _ => Ok(Self::ClaudeLogin),
        }
    }

    /// What Claude starts with for `method_id`, the method Bruk last signed in with. `None` when
    /// it was an API key that's no longer in the Keychain. A cloud sign-in missing a setting can't
    /// work, so it is [`AgentError::AuthRequired`], saying what's missing: the status says it
    /// needs signing in, and a session that won't open holds its run rather than failing it.
    pub(crate) fn current(
        ctx: &ModuleContext,
        method_id: Option<&str>,
    ) -> Result<Option<Self>, ModuleError> {
        if let Some(method) = method_id {
            check_access(ctx, method)?;
        }
        let not_set = |provider: &str, missing: &str| {
            ModuleError::from(AgentError::AuthRequired {
                message: format!(
                    "Claude signs in with {provider}, but its {missing} isn't set: set it under {provider} on Claude's settings page."
                ),
            })
        };
        match method_id {
            Some(API_KEY_LOGIN) => Ok(ctx.secrets().get(API_KEY_SECRET)?.map(Self::ApiKey)),
            Some(BEDROCK_LOGIN) => Self::bedrock(ctx)
                .map(Some)
                .map_err(|missing| not_set("Amazon Bedrock", missing)),
            Some(VERTEX_LOGIN) => Self::vertex(ctx)
                .map(Some)
                .map_err(|missing| not_set("Google Vertex AI", missing)),
            _ => Ok(Some(Self::ClaudeLogin)),
        }
    }

    fn bedrock(ctx: &ModuleContext) -> Result<Self, &'static str> {
        Ok(Self::Bedrock {
            region: settings::text(ctx, settings::BEDROCK_REGION_FIELD).ok_or("AWS region")?,
            profile: settings::text(ctx, settings::BEDROCK_PROFILE_FIELD),
        })
    }

    fn vertex(ctx: &ModuleContext) -> Result<Self, &'static str> {
        Ok(Self::Vertex {
            project: settings::text(ctx, settings::VERTEX_PROJECT_FIELD)
                .ok_or("Google Cloud project")?,
            region: settings::text(ctx, settings::VERTEX_REGION_FIELD).ok_or("region")?,
        })
    }

    /// `spec` with the variables Claude reads the sign-in from. A provider the session's own
    /// variables switch on (a project's `CLAUDE_CODE_USE_BEDROCK`, say) is switched off, so the
    /// sign-in Bruk shows is the one Claude uses; Claude's own login leaves them alone.
    pub(crate) fn apply(&self, spec: ProcessSpec) -> ProcessSpec {
        match self {
            Self::ClaudeLogin => spec,
            Self::ApiKey(key) => spec
                .with_env(API_KEY_ENV, key.expose())
                .with_env_remove(USE_BEDROCK_ENV)
                .with_env_remove(USE_VERTEX_ENV)
                .with_env_remove(USE_FOUNDRY_ENV),
            Self::Bedrock { region, profile } => {
                let spec = spec
                    .with_env(USE_BEDROCK_ENV, "1")
                    .with_env(AWS_REGION_ENV, region)
                    .with_env_remove(USE_VERTEX_ENV)
                    .with_env_remove(USE_FOUNDRY_ENV);
                match profile {
                    Some(profile) => spec.with_env(AWS_PROFILE_ENV, profile),
                    None => spec,
                }
            }
            Self::Vertex { project, region } => spec
                .with_env(USE_VERTEX_ENV, "1")
                .with_env(VERTEX_PROJECT_ENV, project)
                .with_env(VERTEX_REGION_ENV, region)
                .with_env_remove(USE_BEDROCK_ENV)
                .with_env_remove(USE_FOUNDRY_ENV),
        }
    }

    /// What the account card shows for the sign-in; `None` for Claude's own login, which
    /// Claude names itself.
    pub(crate) fn account_label(&self) -> Option<String> {
        match self {
            Self::ClaudeLogin => None,
            Self::ApiKey(key) => {
                let chars: Vec<char> = key.expose().chars().collect();
                Some(if chars.len() >= 12 {
                    let last: String = chars[chars.len() - 4..].iter().collect();
                    format!("Anthropic API key (\u{2026}{last})")
                } else {
                    "Anthropic API key".to_owned()
                })
            }
            Self::Bedrock { region, profile } => Some(match profile {
                Some(profile) => format!("Amazon Bedrock \u{b7} {region} \u{b7} profile {profile}"),
                None => format!("Amazon Bedrock \u{b7} {region}"),
            }),
            Self::Vertex { project, region } => {
                Some(format!("Google Vertex AI \u{b7} {project} \u{b7} {region}"))
            }
        }
    }
}

/// Keeps `key` in the Keychain as the key Claude starts with.
pub(crate) fn keep_api_key(ctx: &ModuleContext, key: &SecretString) -> Result<(), ModuleError> {
    ctx.secrets().set(API_KEY_SECRET, API_KEY_LABEL, key)
}

/// Deletes the API key from the Keychain, if Bruk keeps one.
pub(crate) fn forget_api_key(ctx: &ModuleContext) -> Result<(), ModuleError> {
    ctx.secrets().delete(API_KEY_SECRET)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_sign_in_sets_what_claude_reads() {
        let base = || ProcessSpec::new("/opt/claude/claude-agent-acp");
        assert_eq!(Credentials::ClaudeLogin.apply(base()), base());

        let key = Credentials::ApiKey(SecretString::new("sk-ant-api03-abcdefghijkl"));
        let spec = key.apply(base());
        assert_eq!(spec.env[API_KEY_ENV], "sk-ant-api03-abcdefghijkl");
        assert!(spec.removes_var(USE_BEDROCK_ENV) && spec.removes_var(USE_VERTEX_ENV));
        assert_eq!(
            key.account_label().as_deref(),
            Some("Anthropic API key (\u{2026}ijkl)")
        );
        assert_eq!(
            Credentials::ApiKey(SecretString::new("short"))
                .account_label()
                .as_deref(),
            Some("Anthropic API key")
        );
        // Characters, not bytes, decide whether the key is long enough to show its end.
        assert_eq!(
            Credentials::ApiKey(SecretString::new("🔑".repeat(11)))
                .account_label()
                .as_deref(),
            Some("Anthropic API key")
        );
        assert_eq!(
            Credentials::ApiKey(SecretString::new("🔑".repeat(12)))
                .account_label()
                .as_deref(),
            Some("Anthropic API key (\u{2026}🔑🔑🔑🔑)")
        );

        let bedrock = Credentials::Bedrock {
            region: "us-east-1".into(),
            profile: Some("work".into()),
        };
        let spec = bedrock.apply(base());
        assert_eq!(spec.env[USE_BEDROCK_ENV], "1");
        assert_eq!(spec.env[AWS_REGION_ENV], "us-east-1");
        assert_eq!(spec.env[AWS_PROFILE_ENV], "work");
        assert!(!spec.env.contains_key(API_KEY_ENV));
        assert!(spec.removes_var(USE_VERTEX_ENV) && !spec.removes_var(USE_BEDROCK_ENV));
        let no_profile = Credentials::Bedrock {
            region: "eu-west-1".into(),
            profile: None,
        };
        assert!(!no_profile.apply(base()).env.contains_key(AWS_PROFILE_ENV));
        assert_eq!(
            no_profile.account_label().as_deref(),
            Some("Amazon Bedrock \u{b7} eu-west-1")
        );

        let vertex = Credentials::Vertex {
            project: "acme-ai".into(),
            region: "us-east5".into(),
        };
        let spec = vertex.apply(base());
        assert_eq!(spec.env[USE_VERTEX_ENV], "1");
        assert_eq!(spec.env[VERTEX_PROJECT_ENV], "acme-ai");
        assert_eq!(spec.env[VERTEX_REGION_ENV], "us-east5");
        assert!(spec.removes_var(USE_BEDROCK_ENV));
        assert_eq!(
            vertex.account_label().as_deref(),
            Some("Google Vertex AI \u{b7} acme-ai \u{b7} us-east5")
        );
    }
}
