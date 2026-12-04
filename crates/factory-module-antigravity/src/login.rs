//! What Bruk can tell about Antigravity's login, and what it does when a session finds it gone.
//!
//! The login is in the keychain, machine-wide, where another app that runs the server can sign it
//! out, or Google can revoke it, without Bruk knowing. `antigravity-acp` 1.5.2 has no
//! `auth/status`, and nothing short of a prompt proves the login: `settings.json` only names the
//! method sessions start with, which is all a session needs to start. So:
//!
//! - **The status** is signed out when `settings.json` names no method. When it names one, it is
//!   signed in once a turn has worked since Bruk launched or the agent was last signed in
//!   ([`LoginProof`]), and unknown before that ([`unproven`]), which holds nothing back. A server
//!   that answers `auth/status` is believed instead.
//! - **A session that finds the login gone** (its opening or a turn fails with ACP's auth error,
//!   `-32000`, for a reason signing in fixes; the server starts a Google sign-in by itself; or a
//!   turn's reply says its model calls lost the login) forgets the method and what proved the
//!   login, so the status says signed out and sessions ask for a sign-in until there is one again,
//!   and its error says where to sign in again ([`Login`]). An error that only reads like a
//!   sign-in one (an MCP server's, passed on) forgets nothing, and nor does one from a session
//!   opened before a sign-in or sign-out since: the login it found gone may not be the one there
//!   now.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{AgentError, AuthMethod, AuthStatus},
};

use crate::home::GeminiHome;

/// Where people sign in again.
pub(crate) const SIGN_IN_PLACE: &str = "Settings › Providers › Antigravity";

/// What a session that found the server starting a Google sign-in by itself says the server did.
pub(crate) const BROWSER_SIGN_IN: &str = "it couldn't refresh its login and started a Google sign-in in the browser, which Bruk doesn't let a session do";

/// The status when `settings.json` names a method and no turn has proved the login yet: nothing
/// says whether it still works, so it is unknown, with the methods for signing in again.
pub(crate) fn unproven(methods: Vec<AuthMethod>) -> AuthStatus {
    AuthStatus::Unknown {
        reason: "Antigravity doesn't say whether its login still works, so Bruk can't check it before a run. It shows as signed in once a run or chat has used it. If the login was signed out in another app, revoked or deleted, sign in again here.".to_owned(),
        methods,
    }
}

/// The status once a turn has proved the login made with `method`: signed in, machine-wide.
pub(crate) fn proven(method: String) -> AuthStatus {
    AuthStatus::SignedIn {
        method_id: Some(method),
        account_label: None,
        plan: None,
        shared_machine_wide: true,
        linked_login: false,
    }
}

/// Whether a turn has worked since Bruk launched or the agent was last signed in or out, which
/// proves the login, and which login that is: each sign-in started and each sign-out counts as
/// another. Shared by the agent and its sessions, and kept in memory only: after a launch, the
/// first turn proves it again.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoginProof(Arc<ProofState>);

#[derive(Debug, Default)]
struct ProofState {
    proven: AtomicBool,
    login: AtomicU64,
}

impl LoginProof {
    pub(crate) fn is_proven(&self) -> bool {
        self.0.proven.load(Ordering::SeqCst)
    }

    /// The login sessions opened now use.
    fn login(&self) -> u64 {
        self.0.login.load(Ordering::SeqCst)
    }

    /// A turn on `login` worked, which proves it while it's still the login.
    fn prove(&self, login: u64) {
        if self.login() == login {
            self.0.proven.store(true, Ordering::SeqCst);
        }
    }

    /// A session found the login gone: unproven until the next turn works.
    pub(crate) fn clear(&self) {
        self.0.proven.store(false, Ordering::SeqCst);
    }

    /// A sign-in starts, or it signed out: another login from now, unproven until a turn works,
    /// which sessions opened before can neither prove nor forget.
    pub(crate) fn renew(&self) {
        self.0.login.fetch_add(1, Ordering::SeqCst);
        self.clear();
    }
}

/// What a session does when it finds Antigravity isn't signed in, or that it is.
#[derive(Clone)]
pub(crate) struct Login {
    ctx: ModuleContext,
    home: GeminiHome,
    proof: LoginProof,
    /// The login the session was opened with ([`LoginProof::renew`]).
    login: u64,
}

impl Login {
    pub(crate) fn new(ctx: &ModuleContext, home: &GeminiHome, proof: &LoginProof) -> Self {
        Self {
            ctx: ctx.clone(),
            home: home.clone(),
            proof: proof.clone(),
            login: proof.login(),
        }
    }

    /// A turn worked, which proves the login, unless it has been signed in or out since the
    /// session opened.
    pub(crate) fn proved(&self) {
        self.proof.prove(self.login);
    }

    /// `err` from opening a session, saying where to sign in when it is for lack of a login. One
    /// Bruk had a method for is gone ([`Login::lost`]).
    pub(crate) fn opening_failed(&self, err: AgentError) -> AgentError {
        match err {
            AgentError::AuthRequired { message } if self.home.auth_type().is_none() => {
                self.proof.clear();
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

    /// The login a session had is gone (`message` is the server's): forgets the method and what
    /// proved the login, so the status says signed out, and says where to sign in again. A login
    /// signed in or out since the session opened isn't the one it found gone, so it stays.
    pub(crate) fn lost(&self, message: &str) -> AgentError {
        // Even when the turn was cancelled meanwhile. Checked under the lock signing in takes to
        // note the method, so a sign-in made meanwhile is never forgotten.
        let forgotten = self.home.lock(&CancelToken::new()).and_then(|home| {
            if self.proof.login() != self.login {
                return Ok(false);
            }
            self.proof.clear();
            home.forget_sign_in().map(|()| true)
        });
        match forgotten {
            Ok(true) => self.ctx.log().info(
                "sign-in",
                "a session found Antigravity signed out, so Bruk forgot its sign-in method",
            ),
            Ok(false) => self.ctx.log().info(
                "sign-in",
                "a session found Antigravity signed out, but it was signed in or out since the session opened, so Bruk kept its sign-in method",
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
