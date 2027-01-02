//! Keep one source for each example edit. A call, its saved output,
//! the run diff, and the files passed to a review share these lines.
use factory_types::{DiffFileChange, DiffLine, DiffLineKind};
use factory_workflows::changes::{Coverage, Delta, File, Line, Patch, Update};
use std::{collections::BTreeMap, sync::Arc};

pub(super) struct Edit(pub DiffFileChange);

impl Edit {
    pub(super) fn replacement(path: &str, old: &str, new: &str) -> Self {
        let deletions = old.lines().count();
        let additions = new.lines().count();
        let lines = old
            .lines()
            .map(|line| DiffLine {
                kind: DiffLineKind::Removed,
                text: format!("-{line}"),
            })
            .chain(new.lines().map(|line| DiffLine {
                kind: DiffLineKind::Added,
                text: format!("+{line}"),
            }))
            .collect();
        let start = usize::from(deletions > 0);
        Self(DiffFileChange {
            path: path.into(),
            lines,
            additions,
            deletions,
            hunk_header: format!("@@ -{start},{deletions} +1,{additions} @@"),
        })
    }

    pub(super) fn result(&self) -> String {
        let mut result = format!("{}\n{}\n", self.0.path, self.0.hunk_header);
        for line in &self.0.lines {
            result.push_str(&line.text);
            result.push('\n');
        }
        result
    }

    fn patch(&self) -> Patch {
        let mut coords = self
            .0
            .hunk_header
            .split_whitespace()
            .skip(1)
            .take(2)
            .map(|s| {
                s.get(1..)
                    .and_then(|s| s.split(',').next()?.parse::<u32>().ok())
                    .unwrap_or(1)
                    .max(1)
            });
        let (mut before, mut after) = (coords.next().unwrap_or(1).., coords.next().unwrap_or(1)..);
        Arc::new(
            self.0
                .lines
                .iter()
                .map(|line| Line {
                    old: if line.kind == DiffLineKind::Added {
                        None
                    } else {
                        before.next()
                    },
                    new: if line.kind == DiffLineKind::Removed {
                        None
                    } else {
                        after.next()
                    },
                    text: line.text.get(1..).unwrap_or_default().into(),
                })
                .collect(),
        )
    }
}

pub(super) fn snapshot(
    key: String,
    previous: &[File],
    edits: &[Edit],
    writer: Option<&str>,
    gate: Option<String>,
) -> Update {
    let mut files = previous.to_vec();
    let mut patches = BTreeMap::new();
    let mut changed = Vec::new();
    for edit in edits {
        let diff = &edit.0;
        let patch = edit.patch();
        let version = format!("{}-{}", key, diff.path);
        let file = File {
            path: diff.path.clone(),
            renamed_from: None,
            before_mode: patch
                .iter()
                .any(|line| line.old.is_some())
                .then(|| "100644".into()),
            mode: Some("100644".into()),
            binary: false,
            additions: diff.additions,
            deletions: diff.deletions,
            content: Some(version.clone()),
            version: version.clone(),
        };
        patches.insert(version, patch);
        files.retain(|f| f.path != file.path);
        files.push(file.clone());
        changed.push(file);
    }
    let mut attempts = BTreeMap::new();
    if let Some(id) = writer {
        attempts.insert(
            id.to_owned(),
            Delta {
                coverage: Coverage::Complete,
                files: changed,
                provisional: false,
                shared: false,
            },
        );
    }
    Update {
        key,
        files,
        patches,
        coverage: Coverage::Complete,
        attempts,
        lane: None,
        writers: writer.into_iter().map(str::to_owned).collect(),
        gate,
        merged: Vec::new(),
    }
}
