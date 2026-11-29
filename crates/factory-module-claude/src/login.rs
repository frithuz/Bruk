//! Which way Bruk's Claude login was made.
//!
//! The adapter says whether it is signed in, but not with which method, and that decides whether
//! the costs it reports are estimates: a Claude subscription's are worked out from list prices,
//! an Anthropic Console account is billed them. The login lives in Bruk's private config folder,
//! so it is always one Bruk made; Bruk notes the method when signing in, and forgets it when
//! signing out.

use std::{fs, path::PathBuf};

use factory_acp::sign_in::claude::CONSOLE_LOGIN;
use factory_module_api::{ModuleContext, agent::AuthStatus};
use serde_json::{Value, json};

use crate::home::write_atomically;

const LOGIN_FILE: &str = "login.json";

fn path(ctx: &ModuleContext) -> Option<PathBuf> {
    ctx.storage()
        .data_dir()
        .ok()
        .map(|data| data.join(LOGIN_FILE))
}

/// The method Bruk last signed in with, if it remembers one.
pub(crate) fn method(ctx: &ModuleContext) -> Option<String> {
    let bytes = fs::read(path(ctx)?).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("method_id")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .map(str::to_owned)
}

pub(crate) fn remember(ctx: &ModuleContext, method_id: &str) {
    if let Some(path) = path(ctx) {
        let text = json!({ "method_id": method_id }).to_string();
        if let Err(err) = write_atomically(&path, text.as_bytes()) {
            ctx.log().warn(
                "sign-in",
                &format!("couldn't note the sign-in method: {err}"),
            );
        }
    }
}

pub(crate) fn forget(ctx: &ModuleContext) {
    if let Some(path) = path(ctx) {
        let _ = fs::remove_file(path);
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
            method_id: method_id.or(method),
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
        },
        other => other,
    }
}

/// Whether costs are worked out from list prices rather than billed: always, unless the login is
/// known to be an Anthropic Console one. A subscription's are (Claude prices every turn at list
/// prices), and so are those of a login Bruk doesn't know the method of, so they're never shown
/// as billed when they might not be.
pub(crate) fn cost_is_estimate(method: Option<&str>) -> bool {
    method != Some(CONSOLE_LOGIN)
}
