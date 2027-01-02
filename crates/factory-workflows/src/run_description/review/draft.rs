//! A revision is one answer. Keep the original section number, title
//! and paths with the text so a later checkout cannot relabel it.
use crate::{changes::ReviewSeal, run_description::change::Change};
use factory_secrets::SecretRedactor;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftKey {
    pub project: u64,
    pub run: String,
    pub gate: String,
    pub seal: Option<ReviewSeal>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub version: String,
    pub number: usize,
    pub title: String,
    pub files: Vec<String>,
}

impl Section {
    pub fn at(change: &Change, index: usize) -> Self {
        let part = &change.parts[index];
        let mark = part.bookmark(None, change.lane.as_ref());
        Self {
            id: mark.section,
            version: mark.version,
            number: index + 1,
            title: part.title.clone(),
            files: part
                .files
                .iter()
                .map(|item| item.recorded.file.path.clone())
                .collect(),
        }
    }

    pub fn changed(&self, latest: &Change) -> bool {
        !latest.parts.iter().any(|part| {
            let m = part.bookmark(None, latest.lane.as_ref());
            m.section == self.id && m.version == self.version
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub section: Section,
    pub text: String,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub general: String,
    pub notes: BTreeMap<String, Note>,
}

impl Draft {
    pub fn count(&self) -> usize {
        self.notes
            .values()
            .filter(|n| !n.text.trim().is_empty())
            .count()
    }

    pub fn combined(&self) -> String {
        let mut notes = self
            .notes
            .values()
            .filter(|n| !n.text.trim().is_empty())
            .collect::<Vec<_>>();
        notes.sort_by_key(|n| n.section.number);
        let mut parts = notes
            .into_iter()
            .map(|note| {
                let section = &note.section;
                format!(
                    "{}. {} ({})\n{}",
                    section.number,
                    section.title,
                    section.files.join(", "),
                    note.text.trim()
                )
            })
            .collect::<Vec<_>>();
        if !self.general.trim().is_empty() {
            parts.push(self.general.trim().to_string());
        }
        parts.join("\n\n")
    }

    pub fn redacted(&self, redactor: &SecretRedactor) -> Self {
        let mut value = self.clone();
        value.general = redactor.redact(&value.general);
        value.notes.retain(|_, n| !n.text.trim().is_empty());
        for n in value.notes.values_mut() {
            n.section.title = redactor.redact(&n.section.title);
            for path in &mut n.section.files {
                *path = redactor.redact(path);
            }
            n.text = redactor.redact(&n.text);
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn note(number: usize, text: &str, files: Vec<String>) -> Note {
        Note {
            section: Section {
                id: format!("p{number}"),
                version: "v".into(),
                number,
                title: "Check totals".into(),
                files,
            },
            text: text.into(),
        }
    }

    #[test]
    fn keep_the_page_order_even_with_duplicate_titles_long_paths_and_empty_parts() {
        let paths = (0..10_000)
            .map(|i| format!("src/part-{i}.rs"))
            .collect::<Vec<_>>();
        let mut d = Draft {
            general: " General point ".into(),
            ..Default::default()
        };
        for n in [
            note(11, "Last", paths.clone()),
            note(1, " \n ", vec![]),
            note(3, "Fix\nthis", vec!["a".into(), "b".into()]),
        ] {
            d.notes.insert(n.section.id.clone(), n);
        }
        assert_eq!(d.count(), 2);
        assert_eq!(
            d.combined(),
            format!(
                "3. Check totals (a, b)\nFix\nthis\n\n11. Check totals ({})\nLast\n\nGeneral point",
                paths.join(", ")
            )
        );
        d.notes.clear();
        d.general = " \t".into();
        assert_eq!(d.combined(), "");
    }

    #[test]
    fn redact_each_field_before_serializing() {
        let key = "private-value-42";
        let r = SecretRedactor::from_raw_pairs([("TOKEN".into(), key.into())]);
        let mut d = Draft {
            general: key.into(),
            ..Default::default()
        };
        d.notes
            .insert("p1".into(), note(1, key, vec![format!("{key}/file")]));
        d.notes.insert("p2".into(), note(2, " \t", vec![]));
        let safe = d.redacted(&r);
        assert_eq!(safe.notes.len(), 1);
        assert!(!serde_json::to_string(&safe).unwrap().contains(key));
        assert_eq!(safe.combined(), r.redact(&d.combined()));
    }
}
