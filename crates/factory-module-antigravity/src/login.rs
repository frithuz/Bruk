//! What Bruk can tell about Antigravity's login, and what it does when a session finds it gone.
//!
//! The login is in the keychain, machine-wide, where another app that runs the server can sign it
//! out, or Google can revoke it, without Bruk knowing. `antigravity-acp` 1.5.2 has no
//! `auth/status`, and nothing short of a prompt proves the login: `settings.json` only names the
//! method sessions start with, which is all a session needs to start. So:
//!
//! - **The status** is signed out when `settings.json` names no method, and unknown when it names
//!   one ([`unproven`]), rather than signed in. A server that answers `auth/status` is believed
//!   instead.
//! - **A session that finds the login gone** (its opening or a turn fails for lack of a login)
//!   forgets the method, so the status says signed out and sessions ask for a sign-in until there
//!   is one again, and its error says where to sign in again ([`Login`]).

use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{AgentError, AuthMethod, AuthStatus},
};

use crate::home::GeminiHome;

/// Where people sign in again.
pub(crate) const SIGN_IN_PLACE: &str = "Settings › Providers › Antigravity";

/// The status when `settings.json` names a method: nothing says whether the login still works,
/// so it is unknown, with the methods for signing in again.
pub(crate) fn unproven(methods: Vec<AuthMethod>) -> AuthStatus {
    AuthStatus::Unknown {
        reason: "Antigravity doesn't say whether its login still works, so Bruk can't check it before a run. If the login was signed out in another app, revoked or deleted, sign in again here.".to_owned(),
        methods,
    }
}

/// What a session does when it finds Antigravity isn't signed in.
#[derive(Clone)]
pub(crate) struct Login {
    ctx: ModuleContext,
    home: GeminiHome,
}

impl Login {
    pub(crate) fn new(ctx: &ModuleContext, home: &GeminiHome) -> Self {
        Self {
            ctx: ctx.clone(),
            home: home.clone(),
        }
    }

    /// `err` from opening a session, saying where to sign in when it is for lack of a login. One
    /// Bruk had a method for is gone ([`Login::lost`]).
    pub(crate) fn opening_failed(&self, err: AgentError) -> AgentError {
        match err {
            AgentError::AuthRequired { message } if self.home.auth_type().is_none() => {
                AgentError::AuthRequired {
                    message: format!(
                        "Antigravity isn't signed in ({message}). Sign in to it in {SIGN_IN_PLACE}."
                    ),
                }
            }
            AgentError::AuthRequired { message } => self.lost(&message),
            other => other,
        }
    }

    /// The login a session had is gone (`message` is the server's): forgets the method, so the
    /// status says signed out, and says where to sign in again.
    pub(crate) fn lost(&self, message: &str) -> AgentError {
        // Even when the turn was cancelled meanwhile.
        let forgotten = self
            .home
            .lock(&CancelToken::new())
            .and_then(|home| home.forget_sign_in());
        match forgotten {
            Ok(()) => self.ctx.log().info(
                "sign-in",
                "a session found Antigravity signed out, so Bruk forgot its sign-in method",
            ),
            Err(err) => self.ctx.log().warn(
                "sign-in",
                &format!("couldn't forget Antigravity's lost sign-in method: {err}"),
            ),
        }
        AgentError::AuthRequired {
            message: format!(
                "Antigravity is no longer signed in ({message}). Its login may have been signed out in another app that runs antigravity-acp, revoked or deleted. Sign in again in {SIGN_IN_PLACE}."
            ),
        }
    }
}
