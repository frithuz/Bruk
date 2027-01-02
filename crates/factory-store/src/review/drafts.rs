//! One editor per occurrence. Only the in-memory fields may hold
//! unredacted keystrokes. Coalesce writes, recheck the gate on disk
//! and publish only the preview for the latest edit.
use super::{Target, inbox, redact_answers, run_in_background, secrets, target};
use crate::artifacts::database;
use factory_workflows::run_description::review::{Draft, DraftKey, Note, Section};
use nsh_core::element::announce_for_accessibility;
use std::{collections::BTreeMap, sync::Arc};

const STORAGE: &str = "Couldn’t save the draft. Check storage, then edit the note to try again.";
const SECRETS: &str =
    "Couldn’t check project secrets. Check access, then edit the note to try again.";

#[derive(Clone, Default)]
pub(crate) struct Editor {
    key: Option<DraftKey>,
    pub(crate) draft: Draft,
    reviewing: bool,
    revision: u64,
    saving: bool,
    preview: Option<String>,
    problem: Option<&'static str>,
}

impl Target {
    fn draft_key(&self) -> DraftKey {
        DraftKey {
            project: self.project,
            run: self.run.clone(),
            gate: self.gate.clone(),
            seal: self.seal.clone(),
        }
    }
}

pub(crate) fn restore(saved: Vec<(DraftKey, Draft)>) -> BTreeMap<String, Editor> {
    saved
        .into_iter()
        .map(|(key, draft)| {
            (
                key.gate.clone(),
                Editor {
                    key: Some(key),
                    preview: Some(draft.combined()),
                    draft,
                    ..Default::default()
                },
            )
        })
        .collect()
}

fn read<T: Default>(gate: &str, f: impl FnOnce(&Editor) -> T) -> T {
    inbox().with(|s| s.review_notes.get(gate).map(f).unwrap_or_default())
}

pub fn draft(gate: &str) -> String {
    read(gate, |e| e.draft.general.clone())
}

pub fn count(gate: &str) -> usize {
    read(gate, |e| e.draft.count())
}

pub fn note(gate: &str, section: &str) -> Option<Note> {
    read(gate, |e| e.draft.notes.get(section).cloned())
}

pub fn count_label(n: usize) -> String {
    let unit = if n == 1 { "note" } else { "notes" };
    format!("{n} section {unit}")
}

pub fn problem(gate: &str) -> Option<&'static str> {
    read(gate, |e| e.problem)
}

pub fn preview(t: &Target) -> Option<String> {
    inbox().with(|s| match s.review_notes.get(&t.gate) {
        None => Some(String::new()),
        Some(e) if e.key.as_ref() == Some(&t.draft_key()) => e.preview.clone(),
        _ => None,
    })
}

fn edit(gate: &str, update: impl FnOnce(&mut Draft)) {
    let key = target(gate).map(|t| t.draft_key());
    let demo = crate::demo_mode();
    if key.is_none() && !demo {
        return;
    }
    let mut start = None;
    let mut changed = None;
    inbox().update(|s| {
        if s.sending_reviews.contains(gate) {
            return;
        }
        let entry = s.review_notes.entry(gate.into()).or_default();
        if entry.key.is_some() && entry.key != key {
            return;
        }
        let before = entry.draft.count();
        update(&mut entry.draft);
        let after = entry.draft.count();
        if before != after {
            changed = Some(after)
        }
        if s.inbox_selected_id.as_deref() == Some(gate) {
            s.inbox_note_draft = entry.draft.general.clone();
        }
        s.review_feedback.remove(gate);
        entry.key = key.clone();
        entry.revision += 1;
        entry.problem = None;
        if demo {
            let redactor =
                secrets().with_untracked(|s| s.secret_resolver.handled_secrets().redactor());
            entry.preview = Some(redactor.redact(&entry.draft.redacted(&redactor).combined()));
            return;
        }
        entry.preview = None;
        if !entry.saving
            && let Some(key) = key
        {
            entry.saving = true;
            start = Some((key, entry.clone()));
        }
    });
    if let Some(n) = changed {
        announce_for_accessibility(count_label(n));
    }
    if let Some((key, entry)) = start {
        save(key, entry)
    }
}

pub fn set_draft(gate: &str, note: String) {
    edit(gate, |d| d.general = note)
}

pub fn set_note(t: &Target, section: Section, text: Option<String>) {
    if target(&t.gate).as_ref() != Some(t) {
        return;
    }
    edit(&t.gate, |d| {
        if let Some(text) = text {
            d.notes.insert(section.id.clone(), Note { section, text });
        } else {
            d.notes.remove(&section.id);
        }
    });
}

fn save(key: DraftKey, entry: Editor) {
    let revision = entry.revision;
    let db = database();
    let resolver = secrets().with_untracked(|s| s.secret_resolver.clone());
    let worker = resolver.clone();
    let check = key.clone();
    run_in_background(
        "Saving review draft",
        move || {
            let generation = worker.generation();
            redact_answers(&worker, check.project, vec![]).ok_or(SECRETS)?;
            let db = db.ok_or(STORAGE)?;
            let db = db.lock().map_err(|_| STORAGE)?;
            if generation != worker.generation() {
                return Err(SECRETS);
            }
            let redactor = worker.handled_secrets().redactor();
            let safe = entry.draft.redacted(&redactor);
            let combined = redactor.redact(&safe.combined());
            if !db
                .save_review_draft(&check, &entry.draft, &redactor)
                .map_err(|_| STORAGE)?
            {
                return Err(
                    "This review is no longer available. Check the current request in Inbox.",
                );
            }
            Ok(combined)
        },
        move |result| {
            if !secrets().with_untracked(|s| Arc::ptr_eq(&s.secret_resolver, &resolver)) {
                return;
            }
            let mut pending = None;
            inbox().update(|s| {
                let Some(current) = s.review_notes.get_mut(&key.gate) else {
                    return;
                };
                if current.key.as_ref() != Some(&key) {
                    return;
                }
                if current.revision != revision {
                    pending = Some(current.clone());
                    return;
                }
                current.saving = false;
                match result.unwrap_or(Err(STORAGE)) {
                    Ok(text) => current.preview = Some(text),
                    Err(why) => current.problem = Some(why),
                }
            });
            if let Some(newer) = pending {
                save(key, newer)
            }
        },
    );
}

pub fn reviewing(gate: &str) -> bool {
    read(gate, |e| e.reviewing)
}

pub fn show(t: &Target, visible: bool) {
    if target(&t.gate).as_ref() != Some(t) {
        return;
    }
    inbox().update(|s| {
        if !s.sending_reviews.contains(&t.gate) {
            let e = s
                .review_notes
                .entry(t.gate.clone())
                .or_insert_with(|| Editor {
                    key: Some(t.draft_key()),
                    preview: Some(String::new()),
                    ..Default::default()
                });
            e.reviewing = visible;
        }
    })
}

pub(crate) fn discard_prompt(t: Target, answer: factory_workflows::GateAnswer) {
    use nsh_core::element::{AlertDialogRequest, DialogButton, DialogButtonStyle, dialog};
    use nsh_core::prelude::{Owner, spawn};
    let n = count(&t.gate);
    let words = count_label(n);
    let prompt = dialog(AlertDialogRequest {
        id: 0,
        title: Some(format!("Approve run #{} and discard {words}?", t.number)),
        message: Some(format!(
            "{} · Your general note will go with the approval. The section notes will be removed only if it succeeds.",
            t.title
        )),
        buttons: vec![
            DialogButton {
                text: "Cancel".into(),
                style: DialogButtonStyle::Cancel,
            },
            DialogButton {
                text: "Discard and approve".into(),
                style: DialogButtonStyle::Destructive,
            },
        ],
        cancelable: true,
        sheet: false,
        input: None,
    });
    let origin = secrets().with_untracked(|s| s.secret_resolver.clone());
    inbox().update(|s| {
        s.sending_reviews.insert(t.gate.clone());
    });
    Owner::detached().run(|| {
        spawn(async move {
            let result = prompt.await;
            if !secrets().with_untracked(|s| Arc::ptr_eq(&s.secret_resolver, &origin)) {
                return;
            }
            inbox().update(|s| {
                s.sending_reviews.remove(&t.gate);
            });
            if result.index == 1 {
                super::send(&t, answer, super::Reply::Discard);
            }
        })
    });
}
