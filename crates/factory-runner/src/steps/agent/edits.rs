//! Build a unified diff from the reported images only. The source is
//! already redacted by the host. Keep just the preview after this callback.
use super::{AgentEvent, tools::bounded};
use crate::changes::TextChanges;
use factory_module_api::agent::{EditOperation as Op, FileDiff, ToolKind};
use factory_workflows::{
    changes::PatchPart,
    output::{Stream, Writer},
    workflow_run::{TerminalBadgeTone, TerminalLine},
};

const MAX_PATHS: usize = 10;
const NO_LINES: &str = "Bruk didn’t receive the edited lines";

#[derive(Default, Clone)]
pub(super) struct Preview {
    pub paths: Vec<TerminalLine>,
    pub omitted: usize,
}

#[derive(Default)]
pub(super) struct Edits {
    preview: Preview,
    kind: ToolKind,
    provisional: bool,
}

impl Edits {
    pub fn observe(
        &mut self,
        event: &mut AgentEvent,
        mut writer: Option<&mut Writer>,
    ) -> Option<Preview> {
        let (mut diffs, locations, replace, started) = match event {
            AgentEvent::ToolCallStarted(c) => {
                self.kind = c.kind;
                (std::mem::take(&mut c.diffs), &c.locations, false, true)
            }
            AgentEvent::ToolCallUpdated(u) => (
                std::mem::take(&mut u.diffs),
                &u.locations,
                u.replace_diffs,
                false,
            ),
            _ => return None,
        };
        let edit = matches!(
            self.kind,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move
        );
        let pending = diffs.is_empty() && edit;
        if pending && (started || (!locations.is_empty() && self.provisional)) {
            diffs.extend(
                locations
                    .iter()
                    .map(|p| FileDiff::unavailable(p.path.clone())),
            );
            if diffs.is_empty() {
                diffs.push(FileDiff::unavailable(""));
            }
        }
        if diffs.is_empty() && (!replace || self.preview.paths.is_empty() || self.provisional) {
            return None;
        }
        if replace || self.provisional {
            self.preview = Preview::default();
            if let Some(w) = writer.as_deref_mut() {
                w.replace(Stream::Edits, "");
            }
        }
        self.provisional = pending;
        for diff in diffs {
            let line = save(diff, self.kind, writer.as_deref_mut());
            if self.preview.paths.len() < MAX_PATHS {
                self.preview.paths.push(line);
            } else {
                self.preview.omitted += 1;
            }
        }
        Some(self.preview.clone())
    }
}

fn path_text(path: &std::path::Path) -> String {
    if path.as_os_str().is_empty() {
        return "Path not recorded".into();
    }
    let path = path.to_string_lossy();
    if path.chars().any(char::is_control) {
        format!("{path:?}")
    } else {
        path.into_owned()
    }
}

fn save(edit: FileDiff, kind: ToolKind, mut writer: Option<&mut Writer>) -> TerminalLine {
    let path = path_text(&edit.path);
    let prior = edit.old_path.as_deref().map(path_text);
    let operation = edit.operation.unwrap_or_else(|| match kind {
        ToolKind::Delete => Op::Delete,
        ToolKind::Move => Op::Rename,
        _ if !edit.missing_text && edit.binary != Some(true) && edit.old_text.is_none() => {
            Op::Create
        }
        _ => Op::Modify,
    });
    let badge = match operation {
        Op::Create => "New",
        Op::Rename => "Rename",
        Op::Delete => "Delete",
        _ => "Edit",
    };
    let name = match (&prior, operation) {
        (Some(before), _) => format!("{before} → {path}"),
        (None, Op::Rename) => format!("Previous path not recorded → {path}"),
        _ => path.clone(),
    };
    let mut write = |text: &str| {
        if let Some(w) = writer.as_deref_mut() {
            w.push(Stream::Edits, text)
        }
    };
    write(&format!("{badge}  {name}\n"));
    let detail = if edit.binary == Some(true) {
        write("Binary file\n");
        "Binary file".to_owned()
    } else if edit.missing_text || (edit.old_text.is_none() && operation != Op::Create) {
        write(NO_LINES);
        write("\n");
        NO_LINES.to_owned()
    } else {
        let old = edit.old_text.as_deref().unwrap_or("");
        let new = &edit.new_text;
        let changes = TextChanges::between(old.as_bytes(), new.as_bytes());
        let (added, removed) = changes.counts();
        let label = format!("+{added} −{removed}");
        if added == 0 && removed == 0 {
            write("No text changes\n");
        } else {
            let from = match operation {
                Op::Create => "/dev/null".into(),
                Op::Rename if prior.is_none() => "Previous path not recorded".into(),
                _ => format!("a/{}", prior.as_ref().unwrap_or(&path)),
            };
            let to = if operation == Op::Delete {
                "/dev/null".into()
            } else {
                format!("b/{path}")
            };
            write(&format!("--- {from}\n+++ {to}\n"));
            changes.visit(old, new, |part| match part {
                PatchPart::Header(h) => write(&format!("{h}\n")),
                PatchPart::Row { old, new, text } => {
                    write(if old.is_none() {
                        "+"
                    } else if new.is_none() {
                        "-"
                    } else {
                        " "
                    });
                    write(text);
                    if !text.ends_with('\n') {
                        write("\n\\ No newline at end of file\n");
                    }
                }
            });
        }
        label
    };
    TerminalLine {
        badge: Some(badge.into()),
        badge_tone: TerminalBadgeTone::Info,
        text: bounded(name, 512),
        muted_suffix: Some(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::agent::{ToolCall, ToolCallUpdate};
    use factory_workflows::transcript::EntryId;
    use std::sync::{Arc, Mutex};

    #[test]
    fn preserve_order_and_distinguish_blank_missing_binary_and_deleted_bodies() {
        let parts = Arc::new(Mutex::new(Vec::new()));
        let recorded = parts.clone();
        let mut writer = Writer::new(EntryId::new_v4(), Default::default(), move |chunk| {
            recorded.lock().unwrap().push(chunk)
        });
        let mut edits = Edits::default();
        let mut start = AgentEvent::ToolCallStarted(
            ToolCall::new("e", "edit", ToolKind::Edit)
                .with_diff(FileDiff::new("empty", "").with_old_text("not empty\n"))
                .with_diff(FileDiff::new("new", "new line"))
                .with_diff(FileDiff::unavailable("metadata"))
                .with_diff(FileDiff::new("image", "encoded").with_binary(true)),
        );
        edits.observe(&mut start, Some(&mut writer));
        let mut rename = FileDiff::new("new-name", "same")
            .with_old_text("same")
            .with_operation(Op::Rename);
        rename.old_path = Some("new".into());
        let mut update = AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("e")
                .with_diff(FileDiff::new("empty", "hello\n").with_old_text(""))
                .with_diff(
                    FileDiff::new("gone", "")
                        .with_old_text("deleted\n")
                        .with_operation(Op::Delete),
                )
                .with_diff(rename),
        );
        let preview = edits.observe(&mut update, Some(&mut writer)).unwrap();
        assert_eq!(preview.paths.len(), 7);
        assert_eq!(preview.paths[0].badge.as_deref(), Some("Edit"));
        assert_eq!(preview.paths[1].badge.as_deref(), Some("New"));
        assert_eq!(preview.paths[2].muted_suffix.as_deref(), Some(NO_LINES));
        assert_eq!(
            preview.paths[3].muted_suffix.as_deref(),
            Some("Binary file")
        );
        assert_eq!(preview.paths[4].muted_suffix.as_deref(), Some("+1 −0"));
        assert_eq!(preview.paths[5].badge.as_deref(), Some("Delete"));
        assert_eq!(preview.paths[6].text, "new → new-name");
        assert!(writer.finish(true).complete);
        let saved = parts
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.text())
            .collect::<String>();
        assert_eq!(saved.matches("Edit  empty\n").count(), 2);
        assert!(saved.contains("@@ -1,1 +0,0 @@\n-not empty\n"));
        assert!(saved.contains("@@ -0,0 +1,1 @@\n+new line\n\\ No newline"));
        assert!(saved.contains("--- a/gone\n+++ /dev/null"));
        assert!(!saved.contains("encoded"));
        assert!(saved.contains("Rename  new → new-name\nNo text changes"));
        assert!(saved.find("-not empty").unwrap() < saved.find("+hello").unwrap());
    }

    #[test]
    fn count_changes_around_multiple_regions_and_merge_overlapping_context() {
        let before = (1..=32).map(|n| format!("line {n}\n")).collect::<String>();
        let after = before
            .replace("line 4\n", "4\n")
            .replace("line 8\n", "8\n")
            .replace("line 24\n", "24\nextra\n");
        let changes = TextChanges::between(before.as_bytes(), after.as_bytes());
        assert_eq!(changes.counts(), (4, 3));
        let mut headers = vec![];
        let mut rows = vec![];
        changes.visit(&before, &after, |part| match part {
            PatchPart::Header(h) => headers.push(h.to_string()),
            PatchPart::Row { old, new, .. } => rows.push((old, new)),
        });
        assert_eq!(headers, ["@@ -1,11 +1,11 @@", "@@ -21,7 +21,8 @@"]);
        assert_eq!(rows[0], (Some(1), Some(1)));
        assert!(rows.contains(&(Some(24), None)));
        assert!(rows.contains(&(None, Some(25))));
        assert!(!rows.contains(&(Some(12), Some(12))));
        assert_eq!(rows.last(), Some(&(Some(27), Some(28))));
    }
}
