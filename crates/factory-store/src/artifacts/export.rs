//! An explicit local export belongs to the profile and exact versions shown
//! in its preview. The picker holds metadata only, even for a large selection.
use super::{
    Database, File, StorageError, UNAVAILABLE, core, run_in_background, spawn_blocking_task,
};
use crate::secrets::handled_secrets;
use factory_secrets::HandledSecrets;
use factory_workflow_runtime::audit::sha256;
use nsh_core::{file_dialog::OpenDialog, prelude::*};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use uuid::Uuid;

mod package;

#[derive(Clone)]
pub struct Choice {
    pub title: String,
    pub file: File,
}

impl Choice {
    pub fn details(&self) -> String {
        let v = &self.file.record;
        let schema = v
            .schema_version
            .map_or(String::new(), |n| format!(" · schema v{n}"));
        format!(
            "{} · {}{schema} · {} bytes · attempt {}",
            v.invocation, v.media_type, v.byte_count, v.attempt
        )
    }
}

pub struct Catalog {
    pub project: String,
    pub choices: Vec<Choice>,
    project_ref: String,
    db: Database,
}

impl File {
    pub async fn catalog(self) -> Result<Arc<Catalog>, &'static str> {
        spawn_blocking_task(move || {
            let project = self.record.project_id;
            let db = self.db.lock().ok()?;
            let name = db
                .list_projects()
                .ok()?
                .into_iter()
                .find(|p| p.id == project)?
                .name;
            let profile = db.ensure_db_instance_id().ok()?;
            let project_ref = sha256(format!("bruk.project.v1:{profile}:{project}"));
            let versions = db.artifact_catalog(project, &self.record.run_id).ok()?;
            drop(db);
            let mut numbers = BTreeMap::<_, usize>::new();
            let choices = versions
                .into_iter()
                .map(|(run, record)| {
                    let key = (run, record.invocation.clone(), record.name.clone());
                    let number = numbers.entry(key).or_default();
                    *number += 1;
                    Choice {
                        title: format!("Run #{run} · {} · v{number}", record.name),
                        file: File {
                            db: self.db.clone(),
                            record,
                            previous: None,
                        },
                    }
                })
                .collect();
            Some(Arc::new(Catalog {
                project: name,
                project_ref,
                choices,
                db: self.db,
            }))
        })
        .await
        .ok()
        .flatten()
        .ok_or(UNAVAILABLE)
    }
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Availability {
    Exported,
    Omitted,
    Expired,
    Unavailable,
}

/// Allowlist for JSON Lines v1. Local labels, paths and journal payloads
/// never become fields. A review reference identifies only a gate occurrence.
#[derive(Clone, Serialize)]
struct Record {
    manifest_version: u32,
    project_ref: String,
    run_ref: String,
    producer_ref: String,
    attempt_ref: String,
    output_ref: String,
    version_id: String,
    review_refs: Vec<String>,
    media_type: Option<String>,
    schema_version: Option<u32>,
    byte_count: u64,
    sha256: String,
    availability: Availability,
    file: Option<String>,
    representation: Option<&'static str>,
}

fn opaque(id: &str) -> String {
    if canonical_uuid(id.strip_prefix("run-").unwrap_or(id)) {
        id.into()
    } else {
        // Earlier or imported identities can contain user text.
        sha256(format!("bruk.execution.v1:{id}"))
    }
}

fn canonical_uuid(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id)
}

impl Record {
    /// Resolve one original at a time. A second check can only remove
    /// content from the preview, never turn an omission into an export.
    fn resolve(&mut self, file: &File, secrets: &HandledSecrets) -> Option<Vec<u8>> {
        if file.record.sensitive
            || secrets
                .redactor()
                .matches_bytes(file.record.media_type.as_bytes())
        {
            self.media_type = None;
        }
        if matches!(
            self.availability,
            Availability::Expired | Availability::Unavailable
        ) {
            return None;
        }
        match read(file, secrets) {
            Ok(bytes)
                if self.availability == Availability::Exported && self.media_type.is_some() =>
            {
                self.file = Some(format!("{}.bin", self.version_id));
                self.representation = Some("original");
                return Some(bytes);
            }
            Ok(_) => self.availability = Availability::Omitted,
            Err(reason) => {
                self.availability = reason;
                if reason == Availability::Omitted {
                    self.media_type = None;
                }
            }
        }
        self.file = None;
        self.representation = None;
        None
    }
}

pub struct Item {
    pub choice: Choice,
    record: Record,
}

impl Item {
    pub fn can_preview(&self) -> bool {
        self.choice.file.text()
            && self.record.media_type.is_some()
            && matches!(
                self.record.availability,
                Availability::Exported | Availability::Omitted
            )
    }

    pub fn manifest(&self) -> String {
        serde_json::to_string_pretty(&self.record).expect("manifest has only simple JSON fields")
    }

    pub fn summary(&self) -> String {
        let r = &self.record;
        let label = match r.availability {
            Availability::Exported => "Include original",
            Availability::Omitted if r.media_type.is_none() => "Omit · sensitive",
            Availability::Omitted => "Omit · inventory only",
            Availability::Expired => "Expired",
            Availability::Unavailable => "Unavailable",
        };
        format!(
            "{label} · {} · version {}",
            count(r.review_refs.len(), "review reference"),
            r.version_id
        )
    }
}

fn count(n: usize, unit: &str) -> String {
    let suffix = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{suffix}")
}

pub struct Preview {
    pub items: Vec<Item>,
    secrets: Arc<HandledSecrets>,
    db: Database,
}

impl Preview {
    pub fn summary(&self) -> String {
        let mut runs = BTreeSet::new();
        let mut files = 0;
        let mut bytes = 0;
        for item in &self.items {
            runs.insert(&item.record.run_ref);
            if item.record.availability == Availability::Exported {
                files += 1;
                bytes += item.record.byte_count;
            }
        }
        format!(
            "{} · {} · {} · {bytes} bytes · {} omitted",
            count(runs.len(), "run"),
            count(self.items.len(), "version"),
            count(files, "file"),
            self.items.len() - files
        )
    }

    pub fn choose_folder(
        self: Arc<Self>,
        cancel: Arc<AtomicBool>,
        done: impl FnOnce(Result<String, &'static str>) + 'static,
    ) {
        let answer = pick_paths(
            OpenDialog::folders()
                .title("Export workflow files")
                .button_label("Export here"),
        );
        Owner::detached().run(|| {
            spawn(async move {
                let folder = match answer.await {
                    Ok(paths) => paths.unwrap_or_default().into_iter().next(),
                    Err(_) => return done(Err("Cannot choose a folder.")),
                };
                let Some(folder) = folder else {
                    return done(Ok("Export canceled.".into()));
                };
                if !core()
                    .with_untracked(|c| c.db.as_ref().is_some_and(|db| Arc::ptr_eq(db, &self.db)))
                {
                    return done(Err("Profile changed. Reopen the export preview."));
                }
                run_in_background(
                    "Exporting workflow files",
                    move || self.save(&folder, &cancel),
                    move |result| {
                        done(result.unwrap_or(Err(
                            "Export interrupted. Check for an incomplete package.",
                        )));
                    },
                );
            })
        });
    }
}

// The same protected lookup runs at preview and again just before writing.
// Only availability can narrow between these two checks.
fn read(file: &File, secrets: &HandledSecrets) -> Result<Vec<u8>, Availability> {
    let v = &file.record;
    if v.expired_at.is_some() {
        return Err(Availability::Expired);
    }
    let bytes = file
        .db
        .lock()
        .map_err(|_| Availability::Unavailable)?
        .read_artifact(v.project_id, &v.run_id, &v.version_id)
        .map_err(|err| match err {
            StorageError::Artifact("Local file expired") => Availability::Expired,
            _ => Availability::Unavailable,
        })?;
    if secrets.redactor().matches_bytes(&bytes) {
        return Err(Availability::Omitted);
    }
    if bytes.len() as u64 != v.byte_count || sha256(&bytes) != v.sha256 {
        return Err(Availability::Unavailable);
    }
    Ok(bytes)
}

impl Catalog {
    pub async fn preview(
        self: Arc<Self>,
        selected: BTreeSet<usize>,
        contents: bool,
    ) -> Result<Arc<Preview>, &'static str> {
        let secrets = handled_secrets();
        spawn_blocking_task(move || self.prepare(selected, contents, secrets))
            .await
            .map_err(|_| UNAVAILABLE)?
    }

    fn prepare(
        &self,
        selected: BTreeSet<usize>,
        contents: bool,
        secrets: Arc<HandledSecrets>,
    ) -> Result<Arc<Preview>, &'static str> {
        if selected.is_empty() {
            return Err("Select a file version.");
        }
        let mut items = Vec::new();
        let mut reviews = BTreeMap::<String, BTreeSet<String>>::new();
        let mut last_run = None;
        for i in selected {
            let choice = self.choices.get(i).ok_or(UNAVAILABLE)?;
            let v = &choice.file.record;
            if !canonical_uuid(&v.version_id)
                || v.sha256.len() != 64
                || !v.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err("Invalid version metadata. Refresh local files.");
            }
            if last_run != Some(&v.run_id) {
                last_run = Some(&v.run_id);
                reviews.clear();
                for attempt in self
                    .db
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .artifact_attempts(v.project_id, &v.run_id)
                    .map_err(|_| UNAVAILABLE)?
                {
                    if attempt.review.is_some_and(|r| r.choice.is_some())
                        && let Some(pins) = attempt.scope.inputs
                    {
                        for version in pins.into_values() {
                            reviews
                                .entry(version)
                                .or_default()
                                .insert(opaque(&attempt.attempt));
                        }
                    }
                }
            }
            let producer_ref = sha256(format!(
                "bruk.producer.v1:{}:{}",
                self.project_ref, v.invocation
            ));
            let mut record = Record {
                manifest_version: 1,
                project_ref: self.project_ref.clone(),
                run_ref: opaque(&v.run_id),
                output_ref: sha256(format!("bruk.output.v1:{producer_ref}:{}", v.name)),
                producer_ref,
                attempt_ref: opaque(&v.attempt),
                version_id: v.version_id.clone(),
                review_refs: reviews
                    .remove(&v.version_id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                media_type: Some(v.media_type.clone()),
                schema_version: v.schema_version,
                byte_count: v.byte_count,
                sha256: v.sha256.clone(),
                availability: if contents {
                    Availability::Exported
                } else {
                    Availability::Omitted
                },
                file: None,
                representation: None,
            };
            drop(record.resolve(&choice.file, &secrets));
            items.push(Item {
                choice: choice.clone(),
                record,
            });
        }
        Ok(Arc::new(Preview {
            items,
            secrets,
            db: self.db.clone(),
        }))
    }
}
