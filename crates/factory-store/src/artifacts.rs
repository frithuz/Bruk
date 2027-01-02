//! Local operator access. Every operation keeps its originating profile,
//! project, run and exact version. No file data enters a reactive run model.
use crate::{
    jobs::{run_in_background, spawn_blocking_task},
    shell::set_status_message,
    state::core,
};
use factory_storage::{ArtifactAttempt, ArtifactVersion, ProjectDatabase, StorageError};
use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput, UnifiedDiffConfig};
use nsh_core::prelude::*;
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};

type Database = Arc<Mutex<ProjectDatabase>>;
pub mod access;
mod delivery;
pub mod export;
mod retention;
pub use retention::{CleanupPreview, preview_cleanup};
pub(crate) use retention::{database, sweep_on_startup};
const UNAVAILABLE: &str = "Cannot read local files. Check storage and refresh.";
pub(crate) const REJECTED: &str = "A required file could not be verified. Restore the original file or start a new run for a fresh review.";

#[derive(Clone, Default)]
struct Refresh(u64);

pub fn refresh() {
    global::<Refresh>().update(|value| value.0 = value.0.wrapping_add(1));
}

pub fn revision() -> u64 {
    global::<Refresh>().with(|value| value.0)
}

#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    Step {
        run: String,
        row: usize,
        gate: Option<String>,
    },
    Visit {
        run: String,
        attempt: String,
    },
    Gate(String),
}

/// Discover links without opening file bodies, including attempts
/// that share the same transcript row after a manual retry.
pub async fn activity_files(run: String) -> Result<Vec<(usize, String)>, &'static str> {
    let Some(db) = database() else {
        return Ok(Vec::new());
    };
    spawn_blocking_task(move || {
        let db = db.lock().map_err(|_| UNAVAILABLE)?;
        let Some(project) = db.project_for_run(&run).map_err(|_| UNAVAILABLE)? else {
            return Ok(vec![]);
        };
        let versions = db
            .artifact_versions(project, &run)
            .map_err(|_| UNAVAILABLE)?;
        let attempts = db
            .artifact_attempts(project, &run)
            .map_err(|_| UNAVAILABLE)?;
        Ok(attempts
            .into_iter()
            .filter_map(|a| {
                let row = a.row?;
                let files = a.review.as_ref().map_or_else(
                    || {
                        versions
                            .iter()
                            .any(|v| v.attempt == a.attempt && v.invocation == a.invocation)
                    },
                    |r| !r.required.is_empty(),
                );
                files.then_some((row, a.attempt))
            })
            .collect())
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

impl Source {
    fn includes(&self, attempt: &ArtifactAttempt) -> bool {
        match self {
            Self::Visit { attempt: id, .. } => attempt.attempt == *id,
            Self::Step {
                row, gate: None, ..
            } => attempt.row == Some(*row),
            Self::Step { gate: Some(id), .. } | Self::Gate(id) => attempt
                .review
                .as_ref()
                .is_some_and(|review| &review.gate_id == id),
        }
    }

    pub async fn load(self) -> Result<Vec<Row>, &'static str> {
        let Some(db) = core().with_untracked(|c| c.db.clone()) else {
            return Ok(vec![]);
        };
        spawn_blocking_task(move || self.rows(db))
            .await
            .map_err(|_| UNAVAILABLE)?
    }

    fn rows(&self, db: Database) -> Result<Vec<Row>, &'static str> {
        let run = match self {
            Self::Step { run, .. } | Self::Visit { run, .. } => run.as_str(),
            Self::Gate(id) => match id.rsplit_once(":gate:") {
                Some((run, _)) => run,
                None => return Ok(vec![]),
            },
        };
        let (attempts, versions) = {
            let db = db.lock().map_err(|_| UNAVAILABLE)?;
            let Some(project) = db.project_for_run(run).map_err(|_| UNAVAILABLE)? else {
                return Ok(vec![]);
            };
            let attempts = db
                .artifact_attempts(project, run)
                .map_err(|_| UNAVAILABLE)?;
            let versions = db
                .artifact_versions(project, run)
                .map_err(|_| UNAVAILABLE)?;
            (attempts, versions)
        };
        let mut rows = vec![];
        for attempt in attempts.iter().filter(|a| self.includes(a)) {
            let row = |version: &ArtifactVersion| {
                let lineage = versions
                    .iter()
                    .take_while(|v| v.version_id != version.version_id)
                    .filter(|v| v.name == version.name && v.invocation == version.invocation);
                let number = lineage.clone().count() + 1;
                let previous = lineage.last();
                let file = File {
                    db: db.clone(),
                    record: version.clone(),
                    previous: previous.cloned(),
                };
                let status = file.read(version).map(|_| ());
                Row {
                    title: format!("{} · v{number}", version.name),
                    details: format!(
                        "{} · {} bytes · {} · attempt {}",
                        version.media_type, version.byte_count, version.invocation, version.attempt
                    ),
                    review: None,
                    status,
                    required: false,
                    file: Some(file),
                }
            };
            if let Some(review) = &attempt.review {
                let decision = match review.choice.as_deref() {
                    Some("approve") => "Approved",
                    Some("request_changes") => "Changes requested",
                    Some(id) => id,
                    None => "For review",
                };
                for (name, required) in &review.required {
                    let pin = attempt
                        .scope
                        .inputs
                        .as_ref()
                        .and_then(|pins| pins.get(name));
                    let mut item = versions
                        .iter()
                        .find(|v| Some(&v.version_id) == pin)
                        .map(row)
                        .unwrap_or_else(|| Row {
                            title: name.clone(),
                            details: String::new(),
                            review: None,
                            status: Err(if pin.is_some() {
                                "Version unavailable"
                            } else {
                                "No file supplied"
                            }),
                            required: *required,
                            file: None,
                        });
                    let kind = if *required { "Required" } else { "Optional" };
                    item.review = Some(format!("{decision} · {kind} · {name}"));
                    item.required = *required;
                    rows.push(item);
                }
            } else {
                rows.extend(
                    versions
                        .iter()
                        .filter(|v| {
                            v.attempt == attempt.attempt && v.invocation == attempt.invocation
                        })
                        .map(row),
                );
            }
        }
        Ok(rows)
    }
}

#[derive(Clone)]
pub struct Row {
    pub title: String,
    pub details: String,
    pub review: Option<String>,
    pub required: bool,
    pub status: Result<(), &'static str>,
    pub file: Option<File>,
}

#[derive(Clone)]
pub struct File {
    db: Database,
    record: ArtifactVersion,
    previous: Option<ArtifactVersion>,
}

fn is_text(media: &str) -> bool {
    let media = media.to_ascii_lowercase();
    media.starts_with("text/") || media == "application/json" || media.ends_with("+json")
}

impl File {
    pub fn version(&self) -> &str {
        &self.record.version_id
    }

    pub fn digest(&self) -> &str {
        &self.record.sha256
    }

    pub fn text(&self) -> bool {
        is_text(&self.record.media_type)
    }

    pub fn previous(&self) -> Option<&str> {
        self.previous
            .as_ref()
            .filter(|v| v.expired_at.is_none() && is_text(&v.media_type))
            .map(|v| v.version_id.as_str())
    }

    fn read(&self, record: &ArtifactVersion) -> Result<Vec<u8>, &'static str> {
        self.db
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .read_artifact(record.project_id, &record.run_id, &record.version_id)
            .map_err(|err| match err {
                StorageError::Artifact("Required artifact is missing") => "File missing",
                StorageError::Artifact(reason) => reason,
                _ => UNAVAILABLE,
            })
    }

    pub async fn preview(self, compare: bool) -> Result<String, &'static str> {
        spawn_blocking_task(move || {
            let read = |record: &ArtifactVersion| {
                if !is_text(&record.media_type) {
                    return Err("Binary file. Save a copy to inspect it.");
                }
                String::from_utf8(self.read(record)?).map_err(|_| "Invalid UTF-8 text")
            };
            let text = read(&self.record)?;
            if compare {
                let before = read(self.previous.as_ref().ok_or("No earlier version")?)?;
                Ok(changes(&before, &text))
            } else {
                Ok(bounded(&text))
            }
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    pub fn choose_file(self) {
        let extension = if self.text() { "txt" } else { "bin" };
        let name = format!(
            "bruk-file-{}.{extension}",
            factory_types::current_unix_millis()
        );
        let answer = file_dialog()
            .title("Save a Copy")
            .file_name(name)
            .filter(FileFilter::new("Local file", [extension]))
            .button_label("Save")
            .save_file();
        Owner::detached().run(|| {
            spawn(async move {
                let path = match answer.await {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(_) => return set_status_message("Cannot choose a file."),
                };
                run_in_background(
                    "Saving a local file",
                    move || {
                        let bytes = self.read(&self.record)?;
                        save(&path, &bytes, extension)
                    },
                    |result| {
                        set_status_message(match result {
                            Ok(Ok(())) => "Saved a verified copy.",
                            Ok(Err(message)) => message,
                            Err(_) => "Could not save a copy.",
                        });
                    },
                );
            });
        });
    }
}

fn save(path: &Path, bytes: &[u8], extension: &str) -> Result<(), &'static str> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
    {
        return Err("Use the suggested .txt or .bin extension.");
    }
    let write = || -> std::io::Result<()> {
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        Ok(())
    };
    write().map_err(|_| "Could not save a copy. Choose a new file in a writable folder.")
}

// Bound both line count and UTF-8 bytes, even for a single enormous JSON
// string. Render as inert text, escaping control and bidi override codes.
fn bounded(value: &str) -> String {
    let mut display = String::new();
    let mut lines = 0;
    for c in value.chars() {
        if display.len() >= 8192 || lines >= 120 {
            display.push_str("\n… Preview truncated. Save a copy for the complete file.");
            break;
        }
        match c {
            '\n' => {
                display.push(c);
                lines += 1;
            }
            '\t' => display.push(c),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => display.extend(c.escape_default()),
            c if c.is_control() => display.extend(c.escape_default()),
            _ => display.push(c),
        }
    }
    display
}

fn changes(before: &str, after: &str) -> String {
    if before == after {
        return "No changes".into();
    }
    // For large inputs, keep the first change in view even when the
    // identical prefix exceeds the comparison window.
    // A line diff prints the entire removed line first. On a compact JSON
    // report, leave enough room for the replacement in the same preview.
    let limit = if [before, after]
        .into_iter()
        .any(|value| value.lines().any(|line| line.len() > 3072))
    {
        3072
    } else {
        65536
    };
    let common = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let start = if before.len().max(after.len()) > limit {
        before.floor_char_boundary(common.saturating_sub(128))
    } else {
        0
    };
    let window = |s: &str| (s.len().saturating_sub(start)).min(limit) + start;
    let end_a = before.floor_char_boundary(window(before));
    let end_b = after.floor_char_boundary(window(after));
    let input = InternedInput::new(&before[start..end_a], &after[start..end_b]);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let text = diff
        .unified_diff(
            &BasicLineDiffPrinter(&input.interner),
            UnifiedDiffConfig::default(),
            &input,
        )
        .to_string();
    let partial = start > 0 || end_a < before.len() || end_b < after.len();
    if partial {
        bounded(&format!(
            "Partial comparison around the first change\n{text}"
        ))
    } else {
        bounded(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_report_is_bounded_but_changes_beyond_its_preview_are_visible() {
        let text = "🟠".repeat(32768);
        let before = format!("{text}\nOld\n");
        let after = format!("{text}\nNew\n");
        assert!(bounded(&after).len() < 8300);
        assert!(bounded(&after).ends_with("complete file."));
        assert!(bounded(&"row\n".repeat(200)).lines().count() < 125);
        let comparison = changes(&before, &after);
        assert!(comparison.contains("-Old"));
        assert!(comparison.contains("+New"));
        assert!(comparison.contains("Partial comparison"));
        assert_eq!(changes(&after, &after), "No changes");
    }

    #[test]
    fn compact_json_keeps_both_sides_of_a_change_in_the_preview() {
        let report = |state| {
            serde_json::json!({"id": "📋".repeat(3000), "state": state, "text": "x".repeat(12_000)})
                .to_string()
        };
        let comparison = changes(&report("draft"), &report("ready"));
        assert!(comparison.contains("draft"));
        assert!(comparison.contains("ready"));
        assert!(comparison.contains("Partial comparison"));
        assert!(comparison.len() < 8300);
    }

    #[test]
    fn active_content_stays_inert_and_copies_are_private_and_never_overwrite() {
        let text = "<script>unsafe()</script>\u{1b}\u{202e}";
        assert_eq!(bounded(text), r"<script>unsafe()</script>\u{1b}\u{202e}");
        assert!(is_text("text/html"));
        assert!(is_text("application/problem+json"));
        assert!(!is_text("application/octet-stream"));
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("copy.bin");
        assert!(save(&dir.path().join("copy.app"), b"x", "bin").is_err());
        save(&file, &[0, 255], "bin").unwrap();
        assert!(save(&file, b"other", "bin").is_err());
        assert_eq!(std::fs::read(&file).unwrap(), [0, 255]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o177, 0);
            let link = dir.path().join("link.bin");
            symlink(&file, &link).unwrap();
            assert!(save(&link, b"other", "bin").is_err());
            assert_eq!(std::fs::read(&file).unwrap(), [0, 255]);
        }
    }
}
