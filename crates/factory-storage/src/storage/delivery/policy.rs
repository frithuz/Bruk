//! The administrator binds origin aliases to a provider's stable repository
//! ID. The root of trust lives outside the profile and checkout. No remote
//! credential or in-app login is needed to identify a local clone.
use super::*;
use ed25519_dalek::{Signature, VerifyingKey};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::Path,
    process::{Command, Stdio},
};

#[derive(Default)]
pub(in crate::storage) struct Settings {
    pub version: String,
    pub problem: Option<String>,
    pub git_identity: bool,
    pub destination: Option<String>,
    pub repository_id: Option<String>,
    pub host: Option<String>,
    pub(super) issuer: String,
    pub(super) profile: String,
    pub(super) personal_credential: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    body: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    schema: u8,
    issuer: String,
    revision: i64,
    expires_at: i64,
    repositories: Vec<Repository>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    host: String,
    id: String,
    aliases: Vec<String>,
    #[serde(default)]
    git_identity: bool,
    endpoint: Option<String>,
}

type Checked<T> = Result<T, &'static str>;

fn bytes<const N: usize>(s: &str) -> Option<[u8; N]> {
    if !s.is_ascii() || s.len() != N * 2 {
        return None;
    }
    let mut result = [0; N];
    for (i, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(result)
}

fn file(path: &Path) -> Option<Vec<u8>> {
    const MAX_BYTES: u64 = 256 * 1024;
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut data = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 <= MAX_BYTES).then_some(data)
}

fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn alias(name: &str) -> bool {
    name.split_once('/')
        .is_some_and(|(owner, repo)| component(owner) && component(repo))
}

pub(super) fn valid_endpoint(url: &str) -> bool {
    if url.len() > 512 || !url.is_ascii() || url.contains(['@', '?', '#', '\\', '%']) {
        return false;
    }
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    let host = authority.host();
    let local = matches!(host, "127.0.0.1" | "[::1]");
    !host.is_empty()
        && (local || component(host))
        && (authority.as_str() == host || authority.port_u16().is_some())
        && uri.path() == "/v1/logs"
        && (uri.scheme_str() == Some("https") || (local && uri.scheme_str() == Some("http")))
}

fn validate(db: &ProjectDatabase, root: &Path, path: &Path) -> Checked<Policy> {
    let invalid = "Invalid evidence settings";
    let envelope: Envelope =
        serde_json::from_slice(&file(path).ok_or(invalid)?).map_err(|_| invalid)?;
    let policy: Policy = serde_json::from_str(&envelope.body).map_err(|_| invalid)?;
    let unknown = "Unknown evidence issuer";
    let trust = if cfg!(test) {
        root.join("trust.json")
    } else {
        Path::new("/Library/Application Support/Bruk/audit-issuers.json").to_owned()
    };
    let issuers: BTreeMap<String, String> =
        serde_json::from_slice(&file(&trust).ok_or(unknown)?).map_err(|_| unknown)?;
    let key = issuers
        .get(&policy.issuer)
        .and_then(|s| bytes(s))
        .ok_or(unknown)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| unknown)?;
    let bad = "Invalid evidence signature";
    let signature = Signature::from_bytes(&bytes(&envelope.signature).ok_or(bad)?);
    key.verify_strict(envelope.body.as_bytes(), &signature)
        .map_err(|_| bad)?;
    if policy.schema != 1 || policy.revision <= 0 || !component(&policy.issuer) {
        return Err(invalid);
    }
    if policy.expires_at <= current_unix_seconds() {
        return Err("Expired evidence settings");
    }
    let mut ids = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    for repo in &policy.repositories {
        if !component(&repo.host)
            || !component(&repo.id)
            || repo
                .endpoint
                .as_deref()
                .is_some_and(|url| !valid_endpoint(url))
        {
            return Err(invalid);
        }
        let host = repo.host.to_ascii_lowercase();
        if !ids.insert((host.clone(), &repo.id))
            || repo.aliases.is_empty()
            || !repo
                .aliases
                .iter()
                .all(|a| alias(a) && aliases.insert((host.clone(), a.to_ascii_lowercase())))
        {
            return Err("Ambiguous repository identity");
        }
    }
    // Compare-and-advance in SQLite, including across restarts and signing
    // key rotation. The same revision may only mean the same exact bytes.
    let stale = "Reused or outdated evidence revision";
    let digest = format!("{:x}", Sha256::digest(&envelope.body));
    let changed = db
        .conn
        .execute(
            "INSERT INTO audit_policy(issuer,revision,digest) VALUES(?1,?2,?3)
         ON CONFLICT(issuer) DO UPDATE SET revision=excluded.revision,digest=excluded.digest
         WHERE excluded.revision > revision",
            params![policy.issuer, policy.revision, digest],
        )
        .map_err(|_| "Cannot save evidence settings")?;
    if changed == 0
        && db
            .conn
            .query_row(
                "SELECT 1 FROM audit_policy WHERE issuer=?1 AND revision=?2 AND digest=?3",
                params![policy.issuer, policy.revision, digest],
                |_| Ok(()),
            )
            .optional()
            .map_err(|_| stale)?
            .is_none()
    {
        return Err(stale);
    }
    Ok(policy)
}

fn origin(root: &Path) -> Option<(String, String)> {
    // Read only the checkout, never a parent's repository or the editable
    // issue-source preference. Do not propagate a credential-bearing URL.
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args(["-C"])
        .arg(root)
        .args(["remote", "get-url", "--all", "origin"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_CONFIG_COUNT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = std::str::from_utf8(&output.stdout)
        .ok()?
        .strip_suffix('\n')?;
    if raw.contains(['\n', '\r', '?', '#']) {
        return None;
    }
    let (host, path) = if let Some((scheme, location)) = raw.split_once("://") {
        if !matches!(scheme, "https" | "ssh") {
            return None;
        }
        let (authority, path) = location.split_once('/')?;
        (authority.rsplit('@').next()?, path)
    } else {
        raw.strip_prefix("git@")?.split_once(':')?
    };
    let path = path.trim_end_matches('/');
    let name = path.strip_suffix(".git").unwrap_or(path);
    (component(host) && alias(name)).then(|| (host.to_ascii_lowercase(), name.to_owned()))
}

pub(super) fn organization(db: &ProjectDatabase, project: ProjectId) -> Checked<Option<Settings>> {
    let Some(parent) = db.path().and_then(Path::parent) else {
        return Ok(None);
    };
    let root = parent.join("Evidence");
    let path = root.join("settings.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("Cannot read evidence settings"),
        Ok(_) => {}
    }
    if !fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir()) {
        return Err("Invalid evidence settings folder");
    }
    let policy = validate(db, &root, &path)?;
    let checkout: String = db
        .conn
        .query_row(
            "SELECT root_path FROM projects WHERE id=?1",
            [project as i64],
            |row| row.get(0),
        )
        .map_err(|_| "Unknown evidence project")?;
    let (host, name) = origin(Path::new(&checkout)).ok_or("Ambiguous repository identity")?;
    let Some(repo) = policy.repositories.into_iter().find(|repo| {
        repo.host.eq_ignore_ascii_case(&host)
            && repo.aliases.iter().any(|a| a.eq_ignore_ascii_case(&name))
    }) else {
        return Ok(None);
    };
    // When a project becomes managed, never let old personal choices
    // silently resume after a rename, transfer or removal from the roster.
    db.conn
        .execute(
            "UPDATE audit_preferences SET git_identity=0,destination=NULL,credential=NULL,
         revision=revision+1 WHERE project_id=?1 AND (git_identity OR destination IS NOT NULL)",
            [project as i64],
        )
        .map_err(|_| "Cannot retire personal evidence settings")?;
    Ok(Some(Settings {
        version: format!("{}@{}", policy.issuer, policy.revision),
        issuer: policy.issuer,
        destination: repo.endpoint,
        git_identity: repo.git_identity,
        repository_id: Some(repo.id),
        host: Some(host),
        profile: db
            .ensure_db_instance_id()
            .map_err(|_| "Unknown evidence profile")?,
        problem: None,
        personal_credential: None,
    }))
}

pub(in crate::storage) fn settings(db: &ProjectDatabase, project: ProjectId) -> Settings {
    organization(db, project)
        .and_then(|managed| match managed {
            Some(signed) => Ok(signed),
            None => personal::settings(db, project),
        })
        .unwrap_or_else(|reason| Settings {
            version: "invalid".into(),
            problem: Some(reason.into()),
            ..Settings::default()
        })
}

impl ProjectDatabase {
    pub fn audit_configuration(&self, project: ProjectId) -> String {
        settings(self, project).summary()
    }
}

impl Settings {
    pub(super) fn summary(&self) -> String {
        if let Some(problem) = &self.problem {
            return format!(
                "{problem}. Local only. Git identity off. Check the evidence settings and repository."
            );
        }
        let owner = match (&self.host, &self.repository_id) {
            (Some(host), Some(id)) => {
                format!("Managed by {} · {host} repository {id}", self.version)
            }
            _ if self.git_identity || self.destination.is_some() => "Personal".to_owned(),
            _ => return "Local only".to_owned(),
        };
        let identity = if self.git_identity { "on" } else { "off" };
        let destination = self.destination.as_deref().unwrap_or("Local only");
        format!("{owner} · Git identity {identity} · {destination}")
    }
}

/// Once a run is bound, a new origin may be another alias for the same
/// repository, but it must not turn the run into a different project's.
pub(in crate::storage) fn run_settings(
    db: &ProjectDatabase,
    project: ProjectId,
    run: &str,
) -> Result<Settings, StorageError> {
    let current = settings(db, project);
    let (Some(host), Some(id)) = (&current.host, &current.repository_id) else {
        if (current.git_identity || current.destination.is_some())
            && db.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_enrollments WHERE run_id=?1)",
                [run],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(Settings {
                version: "invalid".into(),
                problem: Some("Organization settings unavailable for this run".into()),
                ..Settings::default()
            });
        }
        return Ok(current);
    };
    db.conn.execute(
        "INSERT INTO audit_enrollments(run_id,issuer,host,repository_id)
         VALUES (?1,?2,?3,?4) ON CONFLICT(run_id) DO NOTHING",
        params![run, current.issuer, host, id],
    )?;
    let same = db.conn.query_row(
        "SELECT issuer=?2 AND host=?3 AND repository_id=?4
         FROM audit_enrollments WHERE run_id=?1",
        params![run, current.issuer, host, id],
        |row| row.get::<_, bool>(0),
    )?;
    if same {
        Ok(current)
    } else {
        Ok(Settings {
            version: "invalid".into(),
            problem: Some("Repository identity changed during this run".into()),
            ..Settings::default()
        })
    }
}
