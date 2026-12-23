//! Which way Bruk's Claude login was made.
//!
//! The adapter says whether it is signed in, but not with which of its methods, and that decides
//! whether the costs it reports are estimates: a Claude subscription's are worked out from list
//! prices, an Anthropic Console account or API key is billed them. The subscription login follows the config folder.
//! A Console login can be machine-wide. Bruk notes the method when signing in and
//! forgets it when signing out. For Bruk's own sign-ins (an API key, Amazon Bedrock, Google Vertex
//! AI) the method also says what Claude starts with ([`crate::credentials`]).

use std::{fs, path::PathBuf};

use factory_acp::sign_in::claude::{API_KEY_LOGIN, CONSOLE_LOGIN};
use factory_module_api::{ModuleContext, ModuleError, agent::AuthStatus};
use serde_json::{Value, json};

use crate::home::write_atomically;

const LOGIN_FILE: &str = "login.json";

fn path(ctx: &ModuleContext) -> Option<PathBuf> {
    ctx.account_data_dir()
        .ok()
        .map(|data| data.join(LOGIN_FILE))
}

/// The method Bruk last signed in with, if it remembers one.
pub(crate) fn method(ctx: &ModuleContext) -> Option<String> {
    noted(ctx, "method_id")
}

/// The browser login whose command succeeded without Claude reporting it yet.
pub(crate) fn pending(ctx: &ModuleContext) -> Option<String> {
    noted(ctx, "pending_method_id")
}

fn noted(ctx: &ModuleContext, key: &str) -> Option<String> {
    let bytes = fs::read(path(ctx)?).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .map(str::to_owned)
}

/// Hold only while committing or removing the key and method. A late
/// cancellation cannot race removal and put the key back afterwards.
pub(crate) fn lock(ctx: &ModuleContext) -> Result<fs::File, ModuleError> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(ctx.account_data_dir()?.join(".bruk-login.lock"))
        .map_err(crate::home::io_error)?;
    file.lock().map_err(crate::home::io_error)?;
    Ok(file)
}

/// Notes `method_id` as the method Bruk signed in with.
pub(crate) fn remember(ctx: &ModuleContext, method_id: &str) -> Result<(), ModuleError> {
    let path = ctx.account_data_dir()?.join(LOGIN_FILE);
    let text = json!({ "method_id": method_id }).to_string();
    write_atomically(&path, text.as_bytes())
}

/// Notes `method_id` as signed in with but not yet reported by Claude, beside the method in use.
pub(crate) fn remember_pending(ctx: &ModuleContext, method_id: &str) -> Result<(), ModuleError> {
    let current = method(ctx);
    if current.as_deref() == Some(method_id) {
        return remember(ctx, method_id);
    }
    let path = ctx.account_data_dir()?.join(LOGIN_FILE);
    let text = json!({ "method_id": current, "pending_method_id": method_id }).to_string();
    write_atomically(&path, text.as_bytes())
}

pub(crate) fn forget(ctx: &ModuleContext, reason: &str) {
    let Some(path) = path(ctx) else {
        ctx.log()
            .warn("sign-in", "claude.sign_in_method.forget_failed err=storage");
        return;
    };
    match fs::remove_file(path) {
        Ok(()) => ctx.log().info(
            "sign-in",
            &format!("claude.sign_in_method.forgotten reason={reason}"),
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => ctx.log().warn(
            "sign-in",
            &format!(
                "claude.sign_in_method.forget_failed reason={reason} err={:?}",
                err.kind()
            ),
        ),
    }
}

/// `status` with the method Bruk signed in with, when it is signed in.
pub(crate) fn with_method(status: AuthStatus, method: Option<String>) -> AuthStatus {
    match status {
        AuthStatus::SignedIn {
            method_id,
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
        } => AuthStatus::SignedIn {
            shared_machine_wide: shared_machine_wide
                || method_id.as_deref().or(method.as_deref()) == Some(CONSOLE_LOGIN),
            method_id: method_id.or(method),
            account_label,
            plan,
            linked_login,
        },
        other => other,
    }
}

/// Whether costs are worked out from list prices rather than billed: always, unless the login is
/// known to be an Anthropic Console one or an API key, which Anthropic bills at those prices. A
/// subscription's are (Claude prices every turn at list prices), Amazon's and Google's prices can
/// differ from Anthropic's, and so are those of a login Bruk doesn't know the method of, so they're
/// never shown as billed when they might not be.
pub(crate) fn cost_is_estimate(method: Option<&str>) -> bool {
    !matches!(method, Some(CONSOLE_LOGIN | API_KEY_LOGIN))
}

/// A login without a marker can be a legacy browser login or one the
/// adapter wrote just before a failed reconnect. Check either as well.
pub(crate) fn checks_identity(ctx: &ModuleContext, method: Option<&str>) -> bool {
    ctx.account().is_some() && !method.is_some_and(crate::credentials::is_own)
}

/// Browser logins may report a stable email and organization. If available,
/// pin them to the account across sign-out and reconnect.
pub(crate) fn check_identity(
    ctx: &ModuleContext,
    method: Option<&str>,
    reported: Option<&factory_acp::client::AcpAuthStatus>,
) -> Result<(), factory_module_api::agent::AgentError> {
    if checks_identity(ctx, method) {
        let path = ctx.account_data_dir().map_err(ModuleError::from)?;
        factory_acp::sign_in::check_reported_identity("Claude", &path, None, reported)?;
    }
    Ok(())
}
