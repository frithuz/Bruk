//! Idempotent, crash-safe migration from legacy plaintext storage into OS-native secret stores.
//!
//! Implements §11 of the Bruk Secret Storage specification:
//! 1. `project_secrets` GitHub PATs -> named App GitHub token credentials
//!    (`Internal { purpose: Credential { credential: GitHubToken } }`)
//! 2. `ProjectEnvVar` with `is_secret == true` -> Project Env secret (`Exposure::AgentAndSteps`)
//! 3. Bruk's own MCP server lists (App & Project), which no longer exist: dropped, with their
//!    inline tokens scrubbed from transcripts
//! 4. (Retired) Claude & Codex spawn-settings credential env vars; the spawn settings went with
//!    the CLI drivers, and preferences that still have them drop them when next saved
//! 5. (Retired) OpenRouter keys; OpenRouter was removed, so there is nothing left to migrate
//! 6. Structured JSON transcript scrubbing (`workflow_runs`, `chat_sessions`, `chat_usage`), run
//!    before Steps 1-3 clear any plaintext
//! 7. `DROP TABLE project_secrets`, `PRAGMA wal_checkpoint(TRUNCATE)`, `VACUUM`, `secrets_migration_v1`
//! 8. Legacy `factory.db` + `-wal`/`-shm` scanner & user-confirmed deletion helper
//! 9. Rotation notice metadata ([`MigrationReport`])
//!
//! It also gives, once, the notice about secrets saved as "MCP servers only", which Bruk no
//! longer delivers ([`take_mcp_only_secrets_for_notice`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use secrecy::SecretString;
use zeroize::Zeroize;

use factory_config::{
    mcp::{McpServerDef, McpTransport},
    project_settings::ProjectSettings,
};
use factory_types::{ProjectId, current_unix_seconds};

use crate::storage::{ProjectDatabase, StorageError, TwoStoreSecrets};

use factory_secrets::{
    CredentialKind, EnvScope, Exposure, InternalPurpose, SecretKind, SecretRecord, SecretSource,
    SecretState, compute_preview, contains_env_reference, keychain_account_key,
    keychain_item_label, looks_like_secret_key, new_secret_id,
    redactor::SecretRedactor,
    sanitize_env_segment,
    store::{SecretStore, StoreStatus, write_and_verify},
};

/// `app_settings` marker written once Step 7 completes.
pub const SECRETS_MIGRATION_V1_KEY: &str = "secrets_migration_v1";

/// `app_settings` marker written once the notice about "MCP servers only" secrets was given.
pub const MCP_ONLY_SECRETS_NOTICE_V1_KEY: &str = "mcp_only_secrets_notice_v1";

/// Description of the env secrets Step 2 makes, which also marks a row an interrupted run of it
/// left behind.
const MIGRATED_ENV_DESCRIPTION: &str = "Migrated from project secret variable";

/// Sidecar suffixes scanned alongside legacy `factory.db`.
pub const LEGACY_DATABASE_SIDE_EXTENSIONS: &[&str] = &["", "-wal", "-shm"];

/// Resolution chosen by the user when `bruk.db` was opened at a new filesystem path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathChangeResolution {
    Moved,
    Cloned,
}

/// Summary returned by [`migrate_plaintext_secrets`] so the UI can file a single Inbox item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// True if migration was skipped (already done, Demo Mode, or MemoryStore guard).
    pub skipped: bool,
    /// Non-empty if migration aborted before modifying anything (e.g. Keychain locked/unavailable).
    pub aborted_reason: Option<String>,
    /// Names of value-bearing credentials migrated to the OS Keychain (advised to rotate).
    pub migrated_names: Vec<String>,
    /// Names of migrated Project Env vars kept at `AgentAndSteps` for review.
    pub agent_and_steps_for_review: Vec<String>,
    /// Project Env vars migrated under another name (`old → NEW (project)`), because theirs
    /// wasn't a valid variable name or was taken in the project.
    pub renamed_env_secrets: Vec<String>,
    /// Bruk's own MCP servers (`name` or `name (project)`) that were dropped with credentials
    /// written in them.
    pub removed_mcp_servers: Vec<String>,
    /// Number of persisted workflow runs / chats scrubbed in Step 6.
    pub scrubbed_records: usize,
    /// True once Step 7 (`DROP TABLE project_secrets`, checkpoint, `VACUUM`) completed.
    pub disk_cleanup_completed: bool,
}

impl MigrationReport {
    pub fn has_user_notice(&self) -> bool {
        !self.migrated_names.is_empty()
            || !self.agent_and_steps_for_review.is_empty()
            || !self.renamed_env_secrets.is_empty()
            || !self.removed_mcp_servers.is_empty()
    }

    pub fn rotation_notice_body(&self) -> String {
        let mut lines = Vec::new();
        if !self.migrated_names.is_empty() {
            lines.push(format!(
                "Migrated {} credential(s) into the OS Keychain: {}. Because plaintext previously existed in SQLite and OS backups, consider rotating these credentials.",
                self.migrated_names.len(),
                self.migrated_names.join(", ")
            ));
        }
        if !self.agent_and_steps_for_review.is_empty() {
            lines.push(format!(
                "Migrated project env secret(s) kept as 'Agent and steps' to preserve existing workflows (review in Project Settings › Environment): {}.",
                self.agent_and_steps_for_review.join(", ")
            ));
        }
        if !self.renamed_env_secrets.is_empty() {
            lines.push(format!(
                "Migrated project env secret(s) under a new name, because the old one wasn't a valid variable name or was already taken in the project. Agents and steps now get them as the new name, so update anything that reads the old one: {}.",
                self.renamed_env_secrets.join(", ")
            ));
        }
        if !self.removed_mcp_servers.is_empty() {
            lines.push(format!(
                "Removed the MCP servers you had added in Bruk that held credentials in plaintext: {}. MCP servers now come only from each repository's .agents/mcp_config.json (or .mcp.json); consider rotating those credentials.",
                self.removed_mcp_servers.join(", ")
            ));
        }
        lines.join("\n\n")
    }
}

/// The `Env` secrets saved as "MCP servers only" the first time it's asked, and none after that.
///
/// Bruk no longer handles secrets for MCP servers, so these stay stored but reach no agent, step
/// or server. The caller tells the user about them once ([`mcp_only_secrets_notice_body`]);
/// this records that the notice was given, whether there were any or not.
pub fn take_mcp_only_secrets_for_notice(
    db: &ProjectDatabase,
) -> Result<Vec<SecretRecord>, StorageError> {
    if db
        .get_app_setting_raw(MCP_ONLY_SECRETS_NOTICE_V1_KEY)?
        .is_some()
    {
        return Ok(Vec::new());
    }
    let secrets: Vec<SecretRecord> = db
        .list_secrets()?
        .into_iter()
        .filter(SecretRecord::is_not_delivered)
        .collect();
    db.set_app_setting_raw(
        MCP_ONLY_SECRETS_NOTICE_V1_KEY,
        &current_unix_seconds().to_string(),
    )?;
    Ok(secrets)
}

/// The one-time notice about `secrets` (saved as "MCP servers only"). `project_name` names the
/// project of a project secret.
pub fn mcp_only_secrets_notice_body(
    secrets: &[SecretRecord],
    project_name: impl Fn(ProjectId) -> Option<String>,
) -> String {
    let names: Vec<String> = secrets
        .iter()
        .map(|rec| match rec.project_id().and_then(&project_name) {
            Some(project) => format!("{} (project {project})", rec.name),
            None => rec.name.clone(),
        })
        .collect();
    format!(
        "Bruk no longer gives secrets to MCP servers, so these secrets saved as \"MCP servers only\" are still stored but no longer reach anything: {}. An MCP server that needs one should use the agent's own sign-in for that server instead. Or switch the secret to \"Agent and steps\" (in Settings › Secrets, or the project's Environment & Secrets): that fills the server's ${{VAR}} again, but also makes the secret visible to the agent.",
        names.join(", ")
    )
}

/// Runs the idempotent, crash-safe plaintext-to-Keychain migration on `db`.
///
/// - Never runs when `demo_mode` is true or when `allow_memory_store` is false and `store.is_memory()`.
/// - Aborts without modifying anything if `store.status()` is `Locked` or `Unavailable`.
pub fn migrate_plaintext_secrets(
    db: &ProjectDatabase,
    store: &dyn SecretStore,
    demo_mode: bool,
    allow_memory_store: bool,
) -> Result<MigrationReport, StorageError> {
    let mut report = MigrationReport::default();

    if demo_mode || (!allow_memory_store && store.is_memory()) {
        report.skipped = true;
        return Ok(report);
    }

    if db.get_app_setting_raw(SECRETS_MIGRATION_V1_KEY)?.is_some() {
        report.skipped = true;
        return Ok(report);
    }

    match store.status() {
        StoreStatus::Available => {}
        StoreStatus::Locked => {
            log::warn!("secrets.migration.aborted reason=keychain_locked");
            report.aborted_reason = Some(
                "OS Keychain is locked. Unlock your Keychain so Bruk can migrate existing credentials out of plaintext SQLite.".to_owned(),
            );
            return Ok(report);
        }
        StoreStatus::Unavailable(msg) => {
            log::warn!("secrets.migration.aborted reason=keychain_unavailable detail={msg}");
            report.aborted_reason = Some(format!(
                "OS Keychain is unavailable ({msg}). Bruk aborted credential migration without modifying your database."
            ));
            return Ok(report);
        }
    }

    let db_instance_id = db.ensure_db_instance_id()?;
    let now = current_unix_seconds();
    let projects = db.list_projects()?;
    let project_names: BTreeMap<ProjectId, String> =
        projects.iter().map(|p| (p.id, p.name.clone())).collect();

    let mut prefs = db.load_preferences()?.unwrap_or_default();
    let mut prefs_dirty = false;
    let mut had_value_bearing_failure = false;

    let mut project_settings_map: BTreeMap<ProjectId, ProjectSettings> = BTreeMap::new();
    for p in &projects {
        if let Some(ps) = db.load_project_settings(p.id)? {
            project_settings_map.insert(p.id, ps);
        }
    }
    // The GitHub PATs in `project_secrets`, trimmed. Its other rows go with the table in Step 7.
    let mut legacy_pats: Vec<(ProjectId, String, String)> = Vec::new();
    for (project_id, key, mut raw_val) in db.list_all_legacy_project_secrets()? {
        if key == "github_pat" {
            legacy_pats.push((project_id, key, raw_val.trim().to_owned()));
        }
        raw_val.zeroize();
    }

    // -----------------------------------------------------------------------------------------
    // Step 6, first: Structured JSON transcript scrubbing (valid JSON preserved!)
    // -----------------------------------------------------------------------------------------
    // Every plaintext value Steps 1-3 move or drop is scrubbed before any of them clears its
    // source, so a run stopped partway (Bruk quit at a Keychain prompt, say) never leaves one in
    // transcripts that the next run no longer knows to look for.
    let mut raw_pairs: Vec<(String, String)> = Vec::new();
    for (_, _, pat) in &legacy_pats {
        if !pat.is_empty() {
            raw_pairs.push(("internal".to_owned(), pat.clone()));
        }
    }
    for ps in project_settings_map.values() {
        for ev in ps.env_vars.iter().filter(|v| v.is_secret) {
            let value = ev.value.trim();
            if !value.is_empty() {
                raw_pairs.push((env_secret_base_name(&ev.key), value.to_owned()));
            }
        }
        for server in &ps.legacy_mcp_servers {
            raw_pairs.extend(removed_mcp_server_secrets(server));
        }
    }
    for server in &prefs.modules.legacy_mcp_servers {
        raw_pairs.extend(removed_mcp_server_secrets(server));
    }
    if !raw_pairs.is_empty() {
        let redactor = SecretRedactor::from_raw_pairs(raw_pairs.clone());
        if !redactor.is_empty() {
            report.scrubbed_records = db.scrub_persisted_transcripts(&redactor)?;
        }
        for (_, mut v) in raw_pairs {
            v.zeroize();
        }
    }

    // -----------------------------------------------------------------------------------------
    // Step 1: GitHub PATs from `project_secrets` -> named App GitHub token credentials
    // -----------------------------------------------------------------------------------------
    let existing_secrets = db.list_secrets()?;
    for (project_id, key, pat) in legacy_pats {
        if pat.is_empty() {
            if let Err(err) = db.delete_project_secret(project_id, &key) {
                log::warn!(
                    "secrets.migration.delete_empty_pat_failed project_id={project_id} err={err}"
                );
            }
            continue;
        }
        let proj_name = project_names
            .get(&project_id)
            .cloned()
            .unwrap_or_else(|| format!("project-{project_id}"));
        let name = format!("GitHub PAT ({proj_name})");
        let kind = SecretKind::Internal {
            purpose: InternalPurpose::Credential {
                credential: CredentialKind::GitHubToken,
            },
        };
        let description = format!("Migrated GitHub PAT for {proj_name}");
        let record = left_behind_row(&existing_secrets, &kind, &name, &description)
            .map(|row| SecretRecord {
                updated_at: now,
                ..row
            })
            .unwrap_or_else(|| SecretRecord {
                id: new_secret_id(),
                name: name.clone(),
                kind,
                source: SecretSource::Keychain,
                state: SecretState::NeedsValue,
                description,
                preview: None,
                created_at: now,
                updated_at: now,
                last_used_at: None,
                expires_on: None,
            });
        let secret_val = SecretString::from(pat);
        match atomic_migrate_keychain_secret(
            db,
            store,
            &db_instance_id,
            &record,
            &secret_val,
            Some(&proj_name),
            || {
                let updated = project_settings_map
                    .get(&project_id)
                    .cloned()
                    .map(|mut ps| {
                        ps.github_pat_id = Some(record.id.clone());
                        ps.github_token_last4 = None;
                        ps
                    });
                if let Some(ps) = &updated {
                    db.save_project_settings(project_id, ps)?;
                }
                db.delete_project_secret(project_id, &key)?;
                Ok(updated)
            },
        ) {
            Ok(updated) => {
                if let Some(ps) = updated {
                    project_settings_map.insert(project_id, ps);
                }
                report.migrated_names.push(name);
            }
            Err(err) => {
                log::warn!("secrets.migration.item_failed name={name:?} err={err}");
                had_value_bearing_failure = true;
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Step 2: ProjectEnvVar with `is_secret == true` -> Project Env secret (AgentAndSteps)
    // -----------------------------------------------------------------------------------------
    for p in &projects {
        let Some(ps) = project_settings_map.get(&p.id).cloned() else {
            continue;
        };
        let secret_vars: Vec<_> = ps
            .env_vars
            .iter()
            .filter(|v| v.is_secret)
            .cloned()
            .collect();
        if secret_vars.is_empty() {
            continue;
        }
        let kind = SecretKind::Env {
            scope: EnvScope::Project(p.id),
            exposure: Exposure::AgentAndSteps,
        };
        // Env names taken in this project, ignoring case: its env secrets and its plain
        // variables. App secrets don't count (a project secret overrides one), and neither do
        // the secret variables still to migrate, so the first of two sharing a name keeps it.
        let project_secrets: Vec<SecretRecord> = db
            .list_secrets()?
            .into_iter()
            .filter(|r| r.project_id() == Some(p.id))
            .collect();
        let mut taken: BTreeSet<String> = project_secrets
            .iter()
            .map(|r| r.name.to_ascii_lowercase())
            .chain(
                ps.env_vars
                    .iter()
                    .filter(|v| !v.is_secret)
                    .map(|v| v.key.to_ascii_lowercase()),
            )
            .collect();
        for ev in secret_vars {
            let trimmed = ev.value.trim().to_owned();
            if trimmed.is_empty() {
                if let Some(cur) = project_settings_map.get_mut(&p.id) {
                    cur.env_vars.retain(|v| v.id != ev.id);
                    db.save_project_settings(p.id, cur)?;
                }
                continue;
            }
            let base_name = env_secret_base_name(&ev.key);
            let record = match left_behind_row(
                &project_secrets,
                &kind,
                &base_name,
                MIGRATED_ENV_DESCRIPTION,
            ) {
                Some(row) => SecretRecord {
                    updated_at: now,
                    ..row
                },
                None => SecretRecord {
                    id: new_secret_id(),
                    // Taken names get a number, which the notice reports: agents and steps
                    // now see the variable under it.
                    name: unique_env_name(&base_name, &taken),
                    kind: kind.clone(),
                    source: SecretSource::Keychain,
                    state: SecretState::NeedsValue,
                    description: MIGRATED_ENV_DESCRIPTION.to_owned(),
                    preview: None,
                    created_at: now,
                    updated_at: now,
                    last_used_at: None,
                    expires_on: None,
                },
            };
            let secret_val = SecretString::from(trimmed);
            match atomic_migrate_keychain_secret(
                db,
                store,
                &db_instance_id,
                &record,
                &secret_val,
                Some(&p.name),
                || {
                    let updated = project_settings_map.get(&p.id).cloned().map(|mut cur| {
                        cur.env_vars.retain(|v| v.id != ev.id);
                        cur
                    });
                    if let Some(cur) = &updated {
                        db.save_project_settings(p.id, cur)?;
                    }
                    Ok(updated)
                },
            ) {
                Ok(updated) => {
                    if let Some(cur) = updated {
                        project_settings_map.insert(p.id, cur);
                    }
                    taken.insert(record.name.to_ascii_lowercase());
                    let label = format!("{} ({})", record.name, p.name);
                    if record.name != ev.key {
                        report
                            .renamed_env_secrets
                            .push(format!("{} → {label}", ev.key));
                    }
                    report.migrated_names.push(label.clone());
                    report.agent_and_steps_for_review.push(label);
                }
                Err(err) => {
                    log::warn!(
                        "secrets.migration.item_failed name={:?} project_id={} err={err}",
                        record.name,
                        p.id
                    );
                    had_value_bearing_failure = true;
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Step 3: Bruk's own MCP server lists (App & Project), which no longer exist
    // -----------------------------------------------------------------------------------------
    // MCP servers come only from each repository's file now, so these lists are dropped rather
    // than migrated: saving no longer writes them. Credentials written in them (disabled
    // servers included) were plaintext in SQLite, so they were scrubbed from transcripts above
    // and the notice names their servers.
    let user_mcp_servers = std::mem::take(&mut prefs.modules.legacy_mcp_servers);
    if !user_mcp_servers.is_empty() {
        for server in &user_mcp_servers {
            note_removed_mcp_server(server, server.name.clone(), &mut report);
        }
        prefs_dirty = true;
    }
    for p in &projects {
        let Some(ps) = project_settings_map.get_mut(&p.id) else {
            continue;
        };
        let servers = std::mem::take(&mut ps.legacy_mcp_servers);
        if servers.is_empty() {
            continue;
        }
        for server in &servers {
            note_removed_mcp_server(server, format!("{} ({})", server.name, p.name), &mut report);
        }
        db.save_project_settings(p.id, ps)?;
    }

    if prefs_dirty {
        db.save_preferences(&prefs)?;
    }

    // -----------------------------------------------------------------------------------------
    // Step 7: Disk cleanup once all value-bearing items succeed
    // -----------------------------------------------------------------------------------------
    if !had_value_bearing_failure {
        db.drop_legacy_project_secrets_and_vacuum()?;
        db.set_app_setting_raw(SECRETS_MIGRATION_V1_KEY, &now.to_string())?;
        report.disk_cleanup_completed = true;
    }

    log::info!(
        "secrets.migration.completed migrated={} scrubbed={} disk_cleanup={} had_failures={had_value_bearing_failure}",
        report.migrated_names.len(),
        report.scrubbed_records,
        report.disk_cleanup_completed,
    );
    Ok(report)
}

/// Per-item atomic migration rule (§11):
/// insert `needs_value` -> write & verify Keychain -> in one SQLite transaction mark `ready` +
/// clear plaintext (`clear_source`, whose result is returned).
///
/// A `record` already in the database (one an interrupted run left behind) is filled in rather
/// than inserted. When the transaction fails, a row inserted here and its Keychain item are
/// deleted again, so the plaintext stays where it was for the next launch to migrate afresh.
fn atomic_migrate_keychain_secret<T>(
    db: &ProjectDatabase,
    store: &dyn SecretStore,
    db_instance_id: &str,
    record: &SecretRecord,
    value: &SecretString,
    project_name: Option<&str>,
    clear_source: impl FnOnce() -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let inserted = db.get_secret(&record.id)?.is_none();
    if inserted {
        db.insert_secret_row(record)?;
    }
    let account_key = keychain_account_key(db_instance_id, &record.id);
    let label = keychain_item_label(record, project_name);
    if let Err(err) = write_and_verify(store, &account_key, &label, value) {
        // Roll back the `needs_value` row and leave plaintext untouched for retry.
        if inserted && let Err(rollback) = db.delete_secret_row_only(&record.id) {
            log::warn!(
                "secrets.migration.rollback_failed secret_id={} err={rollback}",
                record.id
            );
        }
        return Err(StorageError::Secret(err.to_string()));
    }
    let preview = {
        use secrecy::ExposeSecret;
        compute_preview(value.expose_secret())
    };
    let mut ready = record.clone();
    ready.state = SecretState::Ready;
    ready.preview = preview;
    let outcome = db.in_transaction(|| {
        db.update_secret_row(&ready)?;
        clear_source()
    });
    // Deleting through a tombstone, so the launch sweep removes the Keychain item if this can't.
    if outcome.is_err()
        && inserted
        && let Err(rollback) = db.delete_secret(store, &record.id)
    {
        log::warn!(
            "secrets.migration.rollback_failed secret_id={} err={rollback}",
            record.id
        );
    }
    outcome
}

/// The `needs_value` Keychain row of `kind` named `name` and described as `description` that a
/// run of this migration stopped partway (say, quit at a Keychain prompt) left behind, if
/// there is one. Its plaintext source is still there, so the item it was made for gets its
/// value now, in it, instead of a second row that would take its name.
fn left_behind_row(
    secrets: &[SecretRecord],
    kind: &SecretKind,
    name: &str,
    description: &str,
) -> Option<SecretRecord> {
    secrets
        .iter()
        .find(|r| {
            r.kind == *kind
                && r.name == name
                && r.description == description
                && r.state == SecretState::NeedsValue
                && matches!(r.source, SecretSource::Keychain)
        })
        .cloned()
}

/// The env secret name for a project variable's `key`: the key itself when it's a valid name,
/// otherwise its sanitized form.
fn env_secret_base_name(key: &str) -> String {
    if factory_secrets::validate_env_name(key).is_ok() {
        key.to_owned()
    } else {
        sanitize_env_segment(key)
    }
}

/// `base`, or the first of `base_2`, `base_3`, … not in `taken` (lowercase names) when
/// `base` is.
fn unique_env_name(base: &str, taken: &BTreeSet<String>) -> String {
    if !taken.contains(&base.to_ascii_lowercase()) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|candidate| !taken.contains(&candidate.to_ascii_lowercase()))
        .expect("an unused name exists")
}

/// The credentials written straight into one of Bruk's removed MCP servers, as
/// `(field, value)`: env values and headers whose names look secret and that aren't a
/// `${VAR}` reference. For `Authorization: Bearer …` the value is the token.
fn inline_mcp_secrets(server: &McpServerDef) -> Vec<(String, String)> {
    let fields = match &server.transport {
        McpTransport::Stdio { env, .. } => env,
        McpTransport::Http { headers, .. } => headers,
    };
    fields
        .iter()
        .filter(|(key, value)| {
            looks_like_secret_key(key) && !value.trim().is_empty() && !contains_env_reference(value)
        })
        .map(|(key, value)| {
            let token = value
                .trim()
                .strip_prefix("Bearer ")
                .map(str::trim)
                .filter(|t| key.eq_ignore_ascii_case("authorization") && !t.is_empty());
            (key.clone(), token.unwrap_or(value).to_owned())
        })
        .collect()
}

/// The inline credentials of one of Bruk's removed MCP servers, labelled for the transcript
/// redactor as `<SERVER>_<FIELD>`.
fn removed_mcp_server_secrets(server: &McpServerDef) -> Vec<(String, String)> {
    inline_mcp_secrets(server)
        .into_iter()
        .map(|(key, raw)| {
            (
                format!(
                    "{}_{}",
                    sanitize_env_segment(&server.name),
                    sanitize_env_segment(&key)
                ),
                raw,
            )
        })
        .collect()
}

/// Puts `label` in the rotation notice when one of Bruk's removed MCP servers had credentials
/// written in it.
fn note_removed_mcp_server(server: &McpServerDef, label: String, report: &mut MigrationReport) {
    if !inline_mcp_secrets(server).is_empty() {
        report.removed_mcp_servers.push(label);
    }
}

// ---------------------------------------------------------------------------------------------
// Step 8: Legacy database & WAL/SHM scanner + user-confirmed deletion
// ---------------------------------------------------------------------------------------------

/// Scans all `legacy_database_paths` for `factory.db` and any `-wal` / `-shm` sidecars.
pub fn find_legacy_database_files(legacy_database_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for db_path in legacy_database_paths {
        let base = db_path.as_os_str().to_string_lossy();
        for ext in LEGACY_DATABASE_SIDE_EXTENSIONS {
            let candidate = PathBuf::from(format!("{base}{ext}"));
            if candidate.is_file() && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

/// Deletes user-confirmed legacy `factory.db` files and their `-wal` / `-shm` sidecars.
pub fn delete_legacy_database_files(paths: &[PathBuf]) -> Result<usize, std::io::Error> {
    let mut removed = 0usize;
    for path in paths {
        if path.is_file() {
            fs::remove_file(path)?;
            removed += 1;
        }
        // Also remove any sidecars if the caller passed only the main `.db` path.
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && ext == "db"
        {
            let base = path.as_os_str().to_string_lossy();
            for suffix in ["-wal", "-shm"] {
                let side = Path::new(&format!("{base}{suffix}")).to_path_buf();
                if side.is_file() {
                    fs::remove_file(&side)?;
                    removed += 1;
                }
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use secrecy::{ExposeSecret, SecretString};
    use tempfile::TempDir;

    use super::*;
    use factory_chat::{ChatEntry, ChatSession, ChatWorkspace};
    use factory_config::{
        AppPreferences, ProjectEnvVar, ProjectSettings,
        mcp::{McpServerDef, McpTransport},
    };
    use factory_secrets::{
        EnvScope, Exposure, MemoryStore, SecretError, SecretKind, SecretRecord, SecretState,
        Sharing,
    };
    use factory_types::{AgentProviderId, ProjectSandboxMode};

    use crate::storage::ProjectDatabase;

    #[test]
    fn full_plaintext_migration_is_idempotent_scrubs_transcripts_and_preserves_bearer_refs() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let db = ProjectDatabase::open(&db_path).unwrap();
        let store = MemoryStore::new();

        let project = db
            .register_project("api", "/tmp/api", "main", "git@github.com:acme/api.git")
            .unwrap();

        // 1) Legacy GitHub PAT in project_secrets
        db.save_project_secret(project.id, "github_pat", "ghp_legacy_secret_token_9876")
            .unwrap();

        // 2) ProjectSettings with secret ProjectEnvVar + MCP servers (inline secret, existing Bearer ${REF}, disabled server)
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .add_env_var("STRIPE_SECRET_KEY", "sk_live_legacy_stripe_123456", true)
            .unwrap();
        settings
            .add_env_var("PUBLIC_API_URL", "https://api.example.com", false)
            .unwrap();
        // Bruk's own servers for the project, saved before they were removed: an inline secret,
        // an existing `Bearer ${REF}`, and a disabled server.
        let legacy_servers = vec![
            McpServerDef {
                name: "linear".to_owned(),
                transport: McpTransport::Http {
                    url: "https://mcp.linear.app/mcp".to_owned(),
                    headers: [
                        (
                            "Authorization".to_owned(),
                            "Bearer lin_api_inline_secret_abc12345".to_owned(),
                        ),
                        (
                            "X-Keep-Ref".to_owned(),
                            "Bearer ${EXISTING_REF_VAR}".to_owned(),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                    sse: false,
                },
                disabled: false,
            },
            McpServerDef {
                name: "disabled-srv".to_owned(),
                transport: McpTransport::Stdio {
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "disabled-mcp".to_owned()],
                    env: [(
                        "API_KEY".to_owned(),
                        "disabled_inline_secret_xyz9876".to_owned(),
                    )]
                    .into_iter()
                    .collect(),
                },
                disabled: true,
            },
            McpServerDef {
                name: "refs-only".to_owned(),
                transport: McpTransport::Stdio {
                    command: "npx".to_owned(),
                    args: Vec::new(),
                    env: [("API_KEY".to_owned(), "${SOME_KEY}".to_owned())]
                        .into_iter()
                        .collect(),
                },
                disabled: false,
            },
        ];
        let mut settings_json = serde_json::to_value(&settings).unwrap();
        settings_json["mcp_servers"] = serde_json::to_value(&legacy_servers).unwrap();
        db.save_project_settings_json(project.id, &settings_json.to_string())
            .unwrap();

        db.save_preferences(&AppPreferences::empty()).unwrap();

        // 3) Chat session containing a leaked secret in JSON
        let mut chat = ChatSession::new(
            "chat-1".to_owned(),
            project.id,
            "api".to_owned(),
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::WorkspaceWrite,
            100,
        );
        chat.workspace = ChatWorkspace::Checkout;
        chat.entries.push(ChatEntry::Assistant {
            text: "Leaked sk_live_legacy_stripe_123456 and lin_api_inline_secret_abc12345 here"
                .to_owned(),
            streaming: false,
        });
        db.save_chat_session(&chat).unwrap();

        // Demo mode MUST skip migration completely (zero data loss, zero Keychain writes).
        let demo_report = migrate_plaintext_secrets(&db, &store, true, true).unwrap();
        assert!(demo_report.skipped);
        assert!(store.is_empty());

        // Real migration (allowing MemoryStore in test).
        let report = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(!report.skipped);
        assert!(report.disk_cleanup_completed);
        assert!(
            report.migrated_names.len() >= 2,
            "{:?}",
            report.migrated_names
        );
        assert_eq!(
            report.agent_and_steps_for_review,
            vec!["STRIPE_SECRET_KEY (api)".to_owned()]
        );
        assert_eq!(
            report.removed_mcp_servers,
            ["linear (api)", "disabled-srv (api)"],
            "only the servers that held credentials"
        );
        assert!(report.rotation_notice_body().contains("linear (api)"));
        assert!(report.scrubbed_records >= 1);
        assert!(report.has_user_notice());

        // Second run is a clean no-op (idempotent marker).
        let second = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(second.skipped);

        // Verify project settings updated cleanly, with Bruk's own MCP servers gone.
        let reloaded_ps = db.load_project_settings(project.id).unwrap().unwrap();
        assert!(reloaded_ps.github_pat_id.is_some());
        assert_eq!(reloaded_ps.env_vars.len(), 1);
        assert_eq!(reloaded_ps.env_vars[0].key, "PUBLIC_API_URL");
        assert!(reloaded_ps.legacy_mcp_servers.is_empty());
        assert!(
            !db.list_secrets()
                .unwrap()
                .iter()
                .any(|r| r.description.contains("MCP server")),
            "dropped, not moved to the Keychain"
        );

        // Verify Step 6 JSON scrubbing kept chat JSON valid & redacted the leaked value, in the
        // transcript and the chat list's line of it.
        let preview = db.list_chat_session_headers().unwrap()[0].preview();
        assert!(
            !preview.contains("sk_live_legacy_stripe_123456"),
            "{preview}"
        );
        assert!(preview.starts_with("Leaked [secret:"), "{preview}");
        let chats = db.list_chat_sessions().unwrap();
        assert_eq!(chats.len(), 1);
        if let ChatEntry::Assistant { text, .. } = &chats[0].entries[0] {
            assert!(!text.contains("sk_live_legacy_stripe_123456"));
            assert!(!text.contains("lin_api_inline_secret_abc12345"));
            assert!(text.contains("[secret:"));
        } else {
            panic!("expected assistant entry");
        }

        // Verify legacy project_secrets table was dropped.
        assert!(
            db.load_project_secret(project.id, "github_pat")
                .unwrap()
                .is_none()
        );
    }

    /// Bruk's old app-wide MCP servers (Settings › Modules) go like a project's: their inline
    /// tokens leave transcripts, the notice names them, and preferences no longer have them.
    #[test]
    fn app_wide_mcp_servers_are_dropped_with_their_tokens_scrubbed_and_named() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("api", "/tmp/api", "main", "").unwrap();

        // Saving no longer writes the old list, so the preferences are saved as an older Bruk
        // left them.
        let legacy_servers = vec![McpServerDef {
            name: "sentry".to_owned(),
            transport: McpTransport::Stdio {
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "sentry-mcp".to_owned()],
                env: [(
                    "SENTRY_AUTH_TOKEN".to_owned(),
                    "sntrys_app_inline_token_123456".to_owned(),
                )]
                .into_iter()
                .collect(),
            },
            disabled: false,
        }];
        let mut prefs_json = serde_json::to_value(AppPreferences::empty()).unwrap();
        prefs_json["modules"]["mcp_servers"] = serde_json::to_value(&legacy_servers).unwrap();
        db.save_preferences_json(&prefs_json.to_string()).unwrap();
        assert_eq!(
            db.load_preferences()
                .unwrap()
                .unwrap()
                .modules
                .legacy_mcp_servers,
            legacy_servers
        );

        let mut chat = ChatSession::new(
            "chat-1".to_owned(),
            project.id,
            "api".to_owned(),
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::WorkspaceWrite,
            100,
        );
        chat.entries.push(ChatEntry::Assistant {
            text: "Using sntrys_app_inline_token_123456 now".to_owned(),
            streaming: false,
        });
        db.save_chat_session(&chat).unwrap();

        let report = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(report.disk_cleanup_completed);
        assert_eq!(report.removed_mcp_servers, ["sentry"]);
        assert!(report.rotation_notice_body().contains(": sentry."));
        assert_eq!(report.scrubbed_records, 1);

        let ChatEntry::Assistant { text, .. } = &db.list_chat_sessions().unwrap()[0].entries[0]
        else {
            panic!("expected assistant entry");
        };
        assert_eq!(text, "Using [secret:SENTRY_SENTRY_AUTH_TOKEN] now");
        assert!(
            db.load_preferences()
                .unwrap()
                .unwrap()
                .modules
                .legacy_mcp_servers
                .is_empty()
        );
    }

    fn project_env_kind(project_id: ProjectId) -> SecretKind {
        SecretKind::Env {
            scope: EnvScope::Project(project_id),
            exposure: Exposure::AgentAndSteps,
        }
    }

    fn stored_value(db: &ProjectDatabase, store: &MemoryStore, secret_id: &str) -> String {
        let account_key = keychain_account_key(&db.ensure_db_instance_id().unwrap(), secret_id);
        store
            .get(&account_key)
            .unwrap()
            .unwrap()
            .expose_secret()
            .to_owned()
    }

    #[test]
    fn env_secrets_with_taken_or_invalid_names_move_under_reported_names_and_cleanup_runs() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("api", "/tmp/api", "main", "").unwrap();
        db.save_preferences(&AppPreferences::empty()).unwrap();

        // A project secret saved while the old variable of that name still waited to migrate.
        let existing = db
            .create_keychain_secret(
                &store,
                SecretRecord::new_keychain("STRIPE_SECRET_KEY", project_env_kind(project.id), 100),
                &SecretString::from("sk_live_saved_by_the_user_1".to_owned()),
                Some("api"),
            )
            .unwrap();
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .add_env_var("STRIPE_SECRET_KEY", "sk_live_old_variable_value_2", true)
            .unwrap();
        settings
            .add_env_var("stripe-webhook", "whsec_old_variable_value_3", true)
            .unwrap();
        settings
            .add_env_var("DEPLOY_TOKEN", "plain-value", false)
            .unwrap();
        // A secret variable sharing a plain one's name, as hand-edited settings can have.
        settings.env_vars.push(ProjectEnvVar {
            id: 99,
            key: "deploy_token".to_owned(),
            value: "dt_old_variable_value_4".to_owned(),
            is_secret: true,
        });
        db.save_project_settings(project.id, &settings).unwrap();

        let report = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(
            report.disk_cleanup_completed,
            "a taken name no longer holds the cleanup up"
        );
        assert_eq!(
            report.renamed_env_secrets,
            [
                "STRIPE_SECRET_KEY → STRIPE_SECRET_KEY_2 (api)",
                "stripe-webhook → STRIPE_WEBHOOK (api)",
                "deploy_token → deploy_token_2 (api)",
            ]
        );
        assert!(
            report
                .rotation_notice_body()
                .contains("stripe-webhook → STRIPE_WEBHOOK (api)")
        );
        assert_eq!(
            report.agent_and_steps_for_review,
            [
                "STRIPE_SECRET_KEY_2 (api)",
                "STRIPE_WEBHOOK (api)",
                "deploy_token_2 (api)"
            ]
        );

        // The secret already there keeps its name and value.
        let kept = db.get_secret(&existing.id).unwrap().unwrap();
        assert_eq!(kept.name, "STRIPE_SECRET_KEY");
        assert_eq!(
            stored_value(&db, &store, &existing.id),
            "sk_live_saved_by_the_user_1"
        );
        let moved: BTreeMap<String, String> = db
            .list_secrets()
            .unwrap()
            .into_iter()
            .filter(|r| r.id != existing.id)
            .map(|r| {
                assert_eq!(r.state, SecretState::Ready);
                let value = stored_value(&db, &store, &r.id);
                (r.name, value)
            })
            .collect();
        assert_eq!(
            moved,
            [
                ("STRIPE_SECRET_KEY_2", "sk_live_old_variable_value_2"),
                ("STRIPE_WEBHOOK", "whsec_old_variable_value_3"),
                ("deploy_token_2", "dt_old_variable_value_4"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into_iter()
            .collect()
        );
        let left = db.load_project_settings(project.id).unwrap().unwrap();
        assert_eq!(
            left.env_vars
                .iter()
                .map(|v| v.key.as_str())
                .collect::<Vec<_>>(),
            ["DEPLOY_TOKEN"]
        );
    }

    #[test]
    fn a_secret_an_interrupted_run_left_needing_a_value_gets_it_and_keeps_its_name() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("api", "/tmp/api", "main", "").unwrap();
        db.save_preferences(&AppPreferences::empty()).unwrap();
        db.save_project_secret(project.id, "github_pat", "ghp_left_behind_token_1234")
            .unwrap();
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .add_env_var("STRIPE_SECRET_KEY", "sk_live_left_behind_value_5", true)
            .unwrap();
        db.save_project_settings(project.id, &settings).unwrap();

        // The rows a run quit at the Keychain prompt left, before either value was written.
        let left_behind = |name: &str, kind: SecretKind, description: &str| {
            let row = SecretRecord {
                id: new_secret_id(),
                name: name.to_owned(),
                kind,
                source: SecretSource::Keychain,
                state: SecretState::NeedsValue,
                description: description.to_owned(),
                preview: None,
                created_at: 50,
                updated_at: 50,
                last_used_at: None,
                expires_on: None,
            };
            db.insert_secret_row(&row).unwrap();
            row
        };
        let env_row = left_behind(
            "STRIPE_SECRET_KEY",
            project_env_kind(project.id),
            MIGRATED_ENV_DESCRIPTION,
        );
        let pat_row = left_behind(
            "GitHub PAT (api)",
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::GitHubToken,
                },
            },
            "Migrated GitHub PAT for api",
        );

        let report = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(report.disk_cleanup_completed);
        assert!(report.renamed_env_secrets.is_empty());
        assert_eq!(db.list_secrets().unwrap().len(), 2);
        for (row, value) in [
            (&env_row, "sk_live_left_behind_value_5"),
            (&pat_row, "ghp_left_behind_token_1234"),
        ] {
            let filled = db.get_secret(&row.id).unwrap().unwrap();
            assert_eq!(
                (filled.name.as_str(), filled.state),
                (row.name.as_str(), SecretState::Ready)
            );
            assert_eq!(stored_value(&db, &store, &row.id), value);
        }
        let settings = db.load_project_settings(project.id).unwrap().unwrap();
        assert_eq!(settings.github_pat_id.as_deref(), Some(pat_row.id.as_str()));
        assert!(settings.env_vars.is_empty());
    }

    #[test]
    fn transcripts_lose_a_value_that_fails_to_move_and_the_next_run_moves_it() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("api", "/tmp/api", "main", "").unwrap();
        db.save_preferences(&AppPreferences::empty()).unwrap();
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .add_env_var("STRIPE_SECRET_KEY", "sk_live_unmoved_value_123456", true)
            .unwrap();
        db.save_project_settings(project.id, &settings).unwrap();
        let mut chat = ChatSession::new(
            "chat-1".to_owned(),
            project.id,
            "api".to_owned(),
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::WorkspaceWrite,
            100,
        );
        chat.entries.push(ChatEntry::Assistant {
            text: "Using sk_live_unmoved_value_123456 now".to_owned(),
            streaming: false,
        });
        db.save_chat_session(&chat).unwrap();

        store.inject_next_set_error(SecretError::Locked);
        let report = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(!report.disk_cleanup_completed);
        assert!(report.migrated_names.is_empty());
        // The value stays where it was, with no secret made for it...
        assert!(db.list_secrets().unwrap().is_empty());
        let kept = db.load_project_settings(project.id).unwrap().unwrap();
        assert_eq!(kept.env_vars[0].value, "sk_live_unmoved_value_123456");
        // ...but no transcript still has it.
        let ChatEntry::Assistant { text, .. } = &db.list_chat_sessions().unwrap()[0].entries[0]
        else {
            panic!("expected assistant entry");
        };
        assert_eq!(text, "Using [secret:STRIPE_SECRET_KEY] now");

        let retry = migrate_plaintext_secrets(&db, &store, false, true).unwrap();
        assert!(retry.disk_cleanup_completed);
        assert_eq!(retry.migrated_names, ["STRIPE_SECRET_KEY (api)"]);
        assert!(
            db.load_project_settings(project.id)
                .unwrap()
                .unwrap()
                .env_vars
                .is_empty()
        );
    }

    #[test]
    fn a_secret_whose_source_fails_to_clear_is_undone_with_what_the_clearing_wrote() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("api", "/tmp/api", "main", "").unwrap();
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        settings
            .add_env_var("API_TOKEN", "tok_plaintext_value_123456", true)
            .unwrap();
        db.save_project_settings(project.id, &settings).unwrap();
        let record = SecretRecord {
            id: new_secret_id(),
            name: "API_TOKEN".to_owned(),
            kind: project_env_kind(project.id),
            source: SecretSource::Keychain,
            state: SecretState::NeedsValue,
            description: MIGRATED_ENV_DESCRIPTION.to_owned(),
            preview: None,
            created_at: 100,
            updated_at: 100,
            last_used_at: None,
            expires_on: None,
        };

        let outcome = atomic_migrate_keychain_secret(
            &db,
            &store,
            &db.ensure_db_instance_id().unwrap(),
            &record,
            &SecretString::from("tok_plaintext_value_123456".to_owned()),
            Some("api"),
            || -> Result<(), StorageError> {
                db.save_project_settings(
                    project.id,
                    &ProjectSettings::empty("api", "/tmp/api", "main"),
                )?;
                Err(StorageError::Secret("disk full".to_owned()))
            },
        );

        assert!(outcome.is_err());
        assert!(db.get_secret(&record.id).unwrap().is_none());
        assert!(store.is_empty(), "the Keychain copy is deleted too");
        assert!(db.list_tombstones().unwrap().is_empty());
        let settings = db.load_project_settings(project.id).unwrap().unwrap();
        assert_eq!(settings.env_vars[0].value, "tok_plaintext_value_123456");
    }

    #[test]
    fn mcp_only_secrets_are_listed_for_the_notice_once() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();
        let project = db.register_project("web", "/tmp/web", "main", "").unwrap();

        for (name, scope, exposure) in [
            (
                "APP_MCP",
                EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                Exposure::RemovedMcpOnly,
            ),
            (
                "PROJECT_MCP",
                EnvScope::Project(project.id),
                Exposure::RemovedMcpOnly,
            ),
            (
                "DELIVERED",
                EnvScope::Project(project.id),
                Exposure::AgentAndSteps,
            ),
        ] {
            let rec = SecretRecord::new_keychain(name, SecretKind::Env { scope, exposure }, 100);
            db.create_keychain_secret(
                &store,
                rec,
                &SecretString::from("secret_value_123456".to_owned()),
                None,
            )
            .unwrap();
        }

        let listed = take_mcp_only_secrets_for_notice(&db).unwrap();
        let mut names: Vec<&str> = listed.iter().map(|r| r.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["APP_MCP", "PROJECT_MCP"]);

        let body = mcp_only_secrets_notice_body(&listed, |id| {
            (id == project.id).then(|| "web".to_owned())
        });
        assert!(body.contains("APP_MCP"));
        assert!(body.contains("PROJECT_MCP (project web)"));
        assert!(!body.contains("DELIVERED"));
        assert!(body.contains("Agent and steps"));

        // The notice is given once.
        assert!(take_mcp_only_secrets_for_notice(&db).unwrap().is_empty());
    }

    #[test]
    fn failed_keychain_replace_preserves_working_ready_secret() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let store = MemoryStore::new();

        let rec = SecretRecord::new_keychain(
            "API_TOKEN",
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                exposure: Exposure::AgentAndSteps,
            },
            100,
        );
        let original = SecretString::from("sk_original_working_value_12345".to_owned());
        let saved = db
            .create_keychain_secret(&store, rec, &original, None)
            .unwrap();
        assert_eq!(saved.state, SecretState::Ready);

        // Simulate Keychain write failure during replace.
        store.inject_next_set_error(SecretError::Locked);
        let replacement = SecretString::from("sk_replacement_failed_value_67890".to_owned());
        assert!(
            db.replace_keychain_secret(&store, &saved.id, &replacement, None, None)
                .is_err()
        );

        // Secret MUST remain Ready with the original working value intact!
        let after = db.get_secret(&saved.id).unwrap().unwrap();
        assert_eq!(after.state, SecretState::Ready);
        let db_id = db.ensure_db_instance_id().unwrap();
        let account_key = factory_secrets::keychain_account_key(&db_id, &saved.id);
        let stored = store.get(&account_key).unwrap().unwrap();
        assert_eq!(stored.expose_secret(), "sk_original_working_value_12345");
    }

    #[test]
    fn delete_project_writes_tombstones_strips_sharing_and_copy_database_resets_instance() {
        let temp = TempDir::new().unwrap();
        let src_path = temp.path().join("src.db");
        let copy_path = temp.path().join("copy.db");
        let db = ProjectDatabase::open(&src_path).unwrap();
        let store = MemoryStore::new();

        let p1 = db.register_project("p1", "/tmp/p1", "main", "").unwrap();
        let p2 = db.register_project("p2", "/tmp/p2", "main", "").unwrap();

        let proj_sec = SecretRecord::new_keychain(
            "P1_SECRET",
            SecretKind::Env {
                scope: EnvScope::Project(p1.id),
                exposure: Exposure::AgentAndSteps,
            },
            100,
        );
        let saved_p1 = db
            .create_keychain_secret(
                &store,
                proj_sec,
                &SecretString::from("p1_secret_value_12345678".to_owned()),
                Some("p1"),
            )
            .unwrap();

        let mut shared_set = BTreeSet::new();
        shared_set.insert(p1.id);
        shared_set.insert(p2.id);
        let app_sec = SecretRecord::new_keychain(
            "SHARED_SECRET",
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::Projects(shared_set),
                },
                exposure: Exposure::AgentAndSteps,
            },
            100,
        );
        let saved_app = db
            .create_keychain_secret(
                &store,
                app_sec,
                &SecretString::from("shared_secret_value_12345678".to_owned()),
                None,
            )
            .unwrap();

        // Copy database before deleting p1: copy must reset db_instance_id and mark Keychain rows needs_value.
        ProjectDatabase::copy_database(&src_path, &copy_path).unwrap();
        let copied_db = ProjectDatabase::open(&copy_path).unwrap();
        assert_ne!(
            db.ensure_db_instance_id().unwrap(),
            copied_db.ensure_db_instance_id().unwrap()
        );
        let copied_sec = copied_db.get_secret(&saved_app.id).unwrap().unwrap();
        assert_eq!(copied_sec.state, SecretState::NeedsValue);

        // Delete p1 in src db: tombstone written, p1 secret gone, p1 stripped from Sharing::Projects.
        db.delete_project(p1.id).unwrap();
        assert!(db.get_secret(&saved_p1.id).unwrap().is_none());
        assert_eq!(db.list_tombstones().unwrap().len(), 1);
        let updated_app = db.get_secret(&saved_app.id).unwrap().unwrap();
        match updated_app.kind {
            SecretKind::Env {
                scope:
                    EnvScope::App {
                        shared_with: Sharing::Projects(set),
                    },
                ..
            } => {
                assert!(!set.contains(&p1.id));
                assert!(set.contains(&p2.id));
            }
            other => panic!("unexpected kind: {other:?}"),
        }

        // Sweep tombstones deletes the Keychain entry.
        let swept = db.sweep_secret_tombstones(&store, true).unwrap();
        assert_eq!(swept, 1);
        assert!(db.list_tombstones().unwrap().is_empty());
    }

    #[test]
    fn finds_and_deletes_legacy_database_and_wal_shm_sidecars() {
        let temp = TempDir::new().unwrap();
        let legacy = temp.path().join("factory.db");
        let wal = temp.path().join("factory.db-wal");
        let shm = temp.path().join("factory.db-shm");
        fs::write(&legacy, b"db").unwrap();
        fs::write(&wal, b"wal").unwrap();
        fs::write(&shm, b"shm").unwrap();

        let found = find_legacy_database_files(std::slice::from_ref(&legacy));
        assert_eq!(found.len(), 3);
        let removed = delete_legacy_database_files(&found).unwrap();
        assert_eq!(removed, 3);
        assert!(!legacy.exists());
        assert!(!wal.exists());
        assert!(!shm.exists());
    }
}
