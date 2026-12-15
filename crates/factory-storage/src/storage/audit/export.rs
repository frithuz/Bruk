//! Portable single-file container. Every record is an opaque UTF-8 file.
//! Its checksum covers the same bytes used as the body of an OTLP log.
use super::{
    Actor, GENESIS, ProjectDatabase, Record, StorageError, current_unix_millis, params, sha256,
    signing::Signed,
};
use serde::{Deserialize, Serialize};
use std::{io::Write, path::Path};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    format: String,
    manifest: Signed,
    records: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    run_id: String,
    key_id: String,
    exported_ms: i64,
    exporter: Actor,
    state: String,
    outcome: Option<String>,
    expected_count: u64,
    chain_head: String,
    records: Vec<FileDigest>,
    redactions: Vec<String>,
    gaps: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct FileDigest {
    sequence: u64,
    sha256: String,
}

impl ProjectDatabase {
    /// Snapshot locally stored bytes, never a fresh inspection of Git or
    /// replay of a transcript. The preview is the file the user can save.
    pub fn audit_export(&self, id: &str) -> Result<Vec<u8>, StorageError> {
        self.in_transaction(|| {
            let key = self.audit_key()?;
            let (count, head, gap) = self.conn.query_row(
                "SELECT count,head,gap FROM audit_runs WHERE run_id=?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)? as u64,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )?;
            let mut manifest = Manifest {
                format: "bruk.manifest.v1".into(),
                run_id: id.into(),
                key_id: key.id.clone(),
                exported_ms: current_unix_millis(),
                exporter: Actor::local(),
                state: "open".into(),
                outcome: None,
                expected_count: count,
                chain_head: head.clone(),
                records: Vec::new(),
                redactions: [
                    "credentials",
                    "transcripts",
                    "prompts",
                    "notes",
                    "command_arguments",
                    "tool_output",
                    "patches",
                    "git_identity_unless_permitted",
                ]
                .map(String::from)
                .to_vec(),
                gaps: gap.into_iter().collect(),
            };
            if key.temporary {
                manifest.gaps.push(
                    "Keychain unavailable. The export manifest uses a temporary signing key."
                        .into(),
                );
            }
            if self.audit_failures.borrow().contains(id) && manifest.gaps.is_empty() {
                manifest
                    .gaps
                    .push("A local write failed. Coverage may be incomplete.".into());
            }
            let mut records = Vec::new();
            let mut previous = GENESIS.to_owned();
            let mut stmt = self
                .conn
                .prepare("SELECT seq,signed FROM audit_events WHERE run_id=?1 ORDER BY seq")?;
            let mut rows = stmt.query([id])?;
            while let Some(row) = rows.next()? {
                let seq = row.get::<_, i64>(0)? as u64;
                let raw: String = row.get(1)?;
                // Never relay unverified data, even if the local DB was edited.
                let Some((event, cp)) = Record::verified(&raw, id, seq) else {
                    manifest.gaps.push(format!("Invalid record {seq} excluded"));
                    continue;
                };
                if event.previous != previous
                    || seq != records.len() as u64 + 1 && manifest.gaps.is_empty()
                {
                    manifest.gaps.push(format!("Broken chain before {seq}"));
                }
                previous = cp.head;
                manifest.records.push(FileDigest {
                    sequence: seq,
                    sha256: sha256(&raw),
                });
                records.push(raw);
                if seq == count && previous == head {
                    manifest.outcome = cp.outcome;
                    manifest.state = cp.state;
                }
            }
            if records.len() as u64 != count || previous != head || count == 0 {
                manifest
                    .gaps
                    .push("Local coverage does not match the last recorded checkpoint".into());
            }
            if !manifest.gaps.is_empty() {
                manifest.state = "incomplete".into();
            }
            let package = Package {
                format: "bruk.audit.v1".into(),
                manifest: key.sign(&manifest)?,
                records,
            };
            Ok(serde_json::to_vec_pretty(&package)?)
        })
    }

    pub fn save_audit_export(
        &self,
        id: &str,
        bytes: &[u8],
        path: &Path,
    ) -> Result<(), StorageError> {
        // A later event may already exist. Verify the actual preview rather
        // than silently substituting a different export at save time.
        let package: Package = serde_json::from_slice(bytes)?;
        let manifest: Manifest = serde_json::from_str(&package.manifest.body)?;
        if package.format != "bruk.audit.v1"
            || manifest.format != "bruk.manifest.v1"
            || manifest.run_id != id
            || !package.manifest.verify(&self.audit_key()?.id)
            || manifest.records.len() != package.records.len()
            || !manifest
                .records
                .iter()
                .zip(&package.records)
                .all(|(f, r)| f.sha256 == sha256(r))
        {
            return Err(StorageError::Audit("The preview changed. Export again."));
        }
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
            || self.path().is_some_and(|db| {
                db == path
                    || db
                        .canonicalize()
                        .is_ok_and(|p| path.canonicalize().as_ref().ok() == Some(&p))
            })
        {
            return Err(StorageError::Audit(
                "Choose a JSON file separate from the open database.",
            ));
        }
        let save = || -> std::io::Result<()> {
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(bytes)?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            Ok(())
        };
        let result = save();
        self.conn.execute("INSERT INTO audit_exports(run_id,recorded_ms,actor,digest,outcome) VALUES (?1,?2,?3,?4,?5)",
            params![id, current_unix_millis(), serde_json::to_string(&Actor::local())?, sha256(bytes),
                if result.is_ok() {"confirmed"} else {"failed"}])?;
        result.map_err(|err| {
            StorageError::Audit(if err.kind() == std::io::ErrorKind::AlreadyExists {
                "Choose a new file name. This file already exists."
            } else {
                "Could not write the export. Check permissions and available space."
            })
        })
    }
}

#[cfg(test)]
mod tests;
