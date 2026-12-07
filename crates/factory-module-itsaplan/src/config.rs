//! The settings at both levels, the module's pane and a project's page, and which value a call
//! uses.

use factory_module_api::{
    ModuleContext, ModuleError, issues::IssueProject, secret::SecretString,
    services::SettingsScope, settings::SettingsMap,
};
use serde_json::Value;

use crate::{API_PATH, DEFAULT_COMPLETED_DAYS, MAX_COMPLETED_DAYS, settings};

/// Where to set the server or key: for one project, or for all of them.
const BOTH_PLACES: &str = "for this project under Project Settings › Issues & intake, or for every project under Settings › Modules › It's a Plan";

/// Where a setting a project uses was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// On the project's page, Project Settings › Issues & intake.
    Project,
    /// On the module's pane, Settings › Modules › It's a Plan, for every project.
    Module,
}

impl Origin {
    /// The origin in log lines.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Module => "module",
        }
    }

    /// The server set here, as Test & Sync names it.
    pub(crate) fn server(self) -> &'static str {
        match self {
            Self::Project => "the server set for this project",
            Self::Module => "the server from Settings › Modules",
        }
    }

    /// The key picked here, as Test & Sync names it.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Project => "the key picked for this project",
            Self::Module => "the key from Settings › Modules",
        }
    }

    /// Where people change the setting.
    pub(crate) fn place(self) -> &'static str {
        match self {
            Self::Project => "under Project Settings › Issues & intake",
            Self::Module => "under Settings › Modules › It's a Plan",
        }
    }
}

/// An It's a Plan server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    /// The address, as [`normalize_server`] gives it (`https://plan.example.com`).
    base: String,
    /// The host, with its port when the address has one.
    host: String,
}

impl Server {
    /// The server at `raw`, or why it isn't one (reading after the field's label).
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        let base = normalize_server(raw)?;
        let host = base["https://".len()..]
            .split('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        Ok(Self { base, host })
    }

    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// The host, for messages and log lines.
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    /// The API's address for `path` (`/me` gives `https://plan.example.com/api/me`).
    pub(crate) fn api_url(&self, path: &str) -> String {
        format!("{}{API_PATH}{path}", self.base)
    }
}

/// `raw` as an It's a Plan server's address: `https://` and a host, with a port and a path if it
/// has them, but no query or fragment. A trailing `/` or `/api` is dropped, so the API's own
/// address works too. The error reads after the field's label (`"has to be an https:// address"`).
pub fn normalize_server(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .get(.."https://".len())
        .filter(|scheme| scheme.eq_ignore_ascii_case("https://"))
        .map(|scheme| &trimmed[scheme.len()..])
    else {
        return Err("has to be an https:// address (https://plan.example.com)".to_owned());
    };
    if rest.chars().any(char::is_whitespace) {
        return Err("can't have spaces in it".to_owned());
    }
    if rest.contains(['?', '#']) {
        return Err("can't have a query (?…) or a fragment (#…)".to_owned());
    }
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if !is_authority(authority) {
        return Err("has to name the server's host (https://plan.example.com)".to_owned());
    }
    let mut path = path.trim_end_matches('/');
    if let Some(stripped) = path.strip_suffix(API_PATH) {
        path = stripped.trim_end_matches('/');
    }
    Ok(format!("https://{}{path}", authority.to_ascii_lowercase()))
}

/// Whether `authority` is a host name or an IP address, with a port or without, and nothing else
/// (no user name).
fn is_authority(authority: &str) -> bool {
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        // An IPv6 address.
        let Some((address, after)) = bracketed.split_once(']') else {
            return false;
        };
        let port = match after {
            "" => None,
            _ => match after.strip_prefix(':') {
                Some(port) => Some(port),
                None => return false,
            },
        };
        let is_address = !address.is_empty()
            && address
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'));
        return is_address && port.is_none_or(is_port);
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let is_host = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.ends_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    is_host && port.is_none_or(is_port)
}

fn is_port(port: &str) -> bool {
    (1..=5).contains(&port.len()) && port.bytes().all(|byte| byte.is_ascii_digit())
}

/// `raw`, trimmed, when it names an It's a Plan project: its `ref`, `<team>.<KEY>`, where the team
/// is its slug or, while it has none, its numeric id, or its `KEY` alone, which the API accepts
/// while only one of the key owner's teams has a project with it. The error reads after the
/// field's label.
pub fn check_project_ref(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    let valid = match trimmed.split_once('.') {
        Some((team, key)) => (is_team_slug(team) || is_team_id(team)) && is_project_key(key),
        None => is_project_key(trimmed),
    };
    if valid {
        Ok(trimmed)
    } else {
        Err("has to be the project's ref, team.KEY (acme.MKT), or its key alone (MKT)".to_owned())
    }
}

/// A team's slug: `^[a-z][a-z0-9-]{0,38}[a-z0-9]$`.
fn is_team_slug(team: &str) -> bool {
    let bytes = team.as_bytes();
    (2..=40).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .last()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// A team's numeric id, which names it in a `ref` while it has no slug.
fn is_team_id(team: &str) -> bool {
    (1..=20).contains(&team.len()) && team.bytes().all(|byte| byte.is_ascii_digit())
}

/// A project's key, as It's a Plan allows them: `^[A-Z][A-Z0-9]{0,9}$`.
fn is_project_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    (1..=10).contains(&bytes.len())
        && bytes[0].is_ascii_uppercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

/// `value` as how many days completed issues stay in view, or why it can't be (reading after the
/// field's label).
pub(crate) fn check_completed_days(value: &Value) -> Result<u32, String> {
    match value.as_u64() {
        Some(days) if days <= u64::from(MAX_COMPLETED_DAYS) => Ok(days as u32),
        _ if value.is_i64() || value.is_u64() => {
            Err(format!("has to be from 0 to {MAX_COMPLETED_DAYS} days"))
        }
        _ => Err("has to be a whole number of days".to_owned()),
    }
}

/// The text setting `id`, trimmed; `None` when it isn't set or is blank.
pub(crate) fn text<'a>(values: &'a SettingsMap, id: &str) -> Option<&'a str> {
    values
        .get(id)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The completed window set in `values`, when one is.
pub(crate) fn completed_days(values: &SettingsMap) -> Option<&Value> {
    values
        .get(settings::COMPLETED_DAYS)
        .filter(|value| !value.is_null())
}

/// What the module's pane has saved, `SettingsScope::Global`.
pub(crate) fn pane_values(ctx: &ModuleContext) -> Result<SettingsMap, ModuleError> {
    ctx.settings()
        .load(SettingsScope::Global)
        .map_err(ModuleError::from)
}

/// Problems with the server and the completed window in `values`, at either level.
pub(crate) fn check_shared(values: &SettingsMap) -> Vec<(&'static str, String)> {
    let mut problems = Vec::new();
    if let Some(server) = text(values, settings::SERVER)
        && let Err(problem) = normalize_server(server)
    {
        problems.push((settings::SERVER, problem));
    }
    if let Some(days) = completed_days(values)
        && let Err(problem) = check_completed_days(days)
    {
        problems.push((settings::COMPLETED_DAYS, problem));
    }
    problems
}

/// The settings a call for a project uses.
#[derive(Debug)]
pub(crate) struct Resolved {
    /// The It's a Plan project's `ref` or key, as set for the project.
    pub(crate) project: String,
    pub(crate) server: Server,
    pub(crate) server_from: Origin,
    pub(crate) key: SecretString,
    pub(crate) key_from: Origin,
    pub(crate) completed_days: u32,
    /// `None` when neither level sets it, so [`DEFAULT_COMPLETED_DAYS`] applies.
    pub(crate) completed_days_from: Option<Origin>,
}

impl Resolved {
    /// Which server and key were used, and where each was set, as Test & Sync says it.
    pub(crate) fn sources(&self) -> String {
        sources(&self.server, self.server_from, self.key_from)
    }
}

/// Which server and key were used, and where each was set (`"Bruk used the server from Settings ›
/// Modules (https://plan.example.com) and the key picked for this project."`).
fn sources(server: &Server, server_from: Origin, key_from: Origin) -> String {
    format!(
        "Bruk used {} ({}) and {}.",
        server_from.server(),
        server.base(),
        key_from.key()
    )
}

/// The server and key a project would use, and where each was set, before the key is read.
pub(crate) struct Picked<'a> {
    pub(crate) server: Server,
    pub(crate) server_from: Origin,
    /// The picked key's reference, which names it in Bruk's secrets.
    pub(crate) reference: &'a str,
    pub(crate) key_from: Origin,
}

impl Picked<'_> {
    /// Which server and key were used, and where each was set ([`Resolved::sources`]).
    pub(crate) fn sources(&self) -> String {
        sources(&self.server, self.server_from, self.key_from)
    }
}

/// The server and key a project's calls use, and where each was set.
pub(crate) struct Connection {
    pub(crate) server: Server,
    pub(crate) server_from: Origin,
    pub(crate) key: SecretString,
    pub(crate) key_from: Origin,
}

/// Why a project has no server and key to use yet.
pub(crate) enum Unready {
    /// Set at neither level: which of the two.
    Missing { server: bool, key: bool },
    /// Set, but not usable (a server that isn't an `https://` address, a key gone from Bruk's
    /// secrets): what's wrong, and where it was set.
    Invalid(ModuleError),
}

impl Unready {
    /// What a call says: what's missing and both places to set it, or what's wrong.
    pub(crate) fn into_error(self) -> ModuleError {
        match self {
            Self::Missing {
                server: true,
                key: true,
            } => ModuleError::invalid_input(format!(
                "Set the It's a Plan server and pick an API key, {BOTH_PLACES}."
            )),
            Self::Missing { server: true, .. } => {
                ModuleError::invalid_input(format!("Set the It's a Plan server, {BOTH_PLACES}."))
            }
            Self::Missing { .. } => {
                ModuleError::invalid_input(format!("Pick an It's a Plan API key, {BOTH_PLACES}."))
            }
            Self::Invalid(err) => err,
        }
    }
}

/// The server and key a project whose own settings are `values` picks: each of its own, or the
/// pane's (`pane`) where it leaves one blank, without reading the key. A server or key set at
/// neither level, or a server that isn't one, is [`Unready`].
pub(crate) fn picked<'a>(
    values: &'a SettingsMap,
    pane: &'a SettingsMap,
) -> Result<Picked<'a>, Unready> {
    let ((raw_server, server_from), (reference, key_from)) = match (
        pick(values, pane, settings::SERVER),
        pick(values, pane, settings::API_KEY),
    ) {
        (Some(server), Some(key)) => (server, key),
        (server, key) => {
            return Err(Unready::Missing {
                server: server.is_none(),
                key: key.is_none(),
            });
        }
    };
    let server = Server::parse(raw_server).map_err(|problem| {
        Unready::Invalid(ModuleError::invalid_input(format!(
            "The It's a Plan server set {} {problem}.",
            server_from.place()
        )))
    })?;
    Ok(Picked {
        server,
        server_from,
        reference,
        key_from,
    })
}

/// The server and key a project whose own settings are `values` uses ([`picked`]), with the key
/// read. Nothing is sent: a server or key set at neither level, a server that isn't one, or a
/// picked key that's gone from Bruk's secrets is [`Unready`].
pub(crate) fn connection(
    ctx: &ModuleContext,
    values: &SettingsMap,
    pane: &SettingsMap,
) -> Result<Connection, Unready> {
    let Picked {
        server,
        server_from,
        reference,
        key_from,
    } = picked(values, pane)?;
    let key = match key_from {
        Origin::Project => read_picked(
            ctx,
            reference,
            "picked for this project",
            "Pick another under Project Settings › Issues & intake.",
        ),
        Origin::Module => read_picked(
            ctx,
            reference,
            "picked under Settings › Modules › It's a Plan",
            "Pick another there.",
        ),
    }
    .map_err(Unready::Invalid)?;
    Ok(Connection {
        server,
        server_from,
        key,
        key_from,
    })
}

/// The project's own value of the setting `id`, or else the pane's.
fn pick<'a>(
    project: &'a SettingsMap,
    pane: &'a SettingsMap,
    id: &str,
) -> Option<(&'a str, Origin)> {
    text(project, id)
        .map(|value| (value, Origin::Project))
        .or_else(|| text(pane, id).map(|value| (value, Origin::Module)))
}

/// The settings every call for `project` uses: each of the project's own, or the pane's where the
/// project leaves it blank. Only the completed window has a default ([`DEFAULT_COMPLETED_DAYS`]).
/// A server or key set at neither level is an error naming both places to set it, and it comes
/// before anything is sent; so does a picked key that's gone from Bruk's secrets, saying at which
/// level it was picked. The project comes after them, as the page asks for it.
pub(crate) fn resolve(
    ctx: &ModuleContext,
    project: &IssueProject,
) -> Result<Resolved, ModuleError> {
    let pane = pane_values(ctx)?;
    let values = &project.settings;
    let Connection {
        server,
        server_from,
        key,
        key_from,
    } = connection(ctx, values, &pane).map_err(Unready::into_error)?;
    let Some(raw_ref) = text(values, settings::PROJECT) else {
        return Err(ModuleError::invalid_input(
            "Pick the It's a Plan project under Project Settings › Issues & intake first.",
        ));
    };
    let project_ref = check_project_ref(raw_ref).map_err(|problem| {
        ModuleError::invalid_input(format!(
            "The It's a Plan project under Project Settings › Issues & intake {problem}."
        ))
    })?;
    let (completed_days, completed_days_from) = match completed_days(values)
        .map(|days| (days, Origin::Project))
        .or_else(|| completed_days(&pane).map(|days| (days, Origin::Module)))
    {
        Some((days, from)) => {
            let days = check_completed_days(days).map_err(|problem| {
                ModuleError::invalid_input(format!(
                    "The days to show completed issues for, set {}, {problem}.",
                    from.place()
                ))
            })?;
            (days, Some(from))
        }
        None => (DEFAULT_COMPLETED_DAYS, None),
    };
    Ok(Resolved {
        project: project_ref.to_owned(),
        server,
        server_from,
        key,
        key_from,
        completed_days,
        completed_days_from,
    })
}

/// The API key picked as `reference`. `picked` says where it was picked, for the error when it's
/// gone or empty, and `pick_again` where to pick another.
pub(crate) fn read_picked(
    ctx: &ModuleContext,
    reference: &str,
    picked: &str,
    pick_again: &str,
) -> Result<SecretString, ModuleError> {
    match ctx.secrets().get_picked(reference)? {
        Some(key) if key.expose().trim().is_empty() => Err(ModuleError::invalid_input(format!(
            "The It's a Plan API key {picked} is empty. Replace it in Settings › Secrets."
        ))),
        Some(key) => Ok(key),
        None => Err(ModuleError::invalid_input(format!(
            "The It's a Plan API key {picked} is no longer in Settings › Secrets. {pick_again}"
        ))),
    }
}
