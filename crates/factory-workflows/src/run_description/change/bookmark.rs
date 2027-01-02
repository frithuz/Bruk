//! A bookmark belongs to one operator and one section of one review.
//! Persist only identities, never a second copy of the review text.
use super::Part;
use crate::NodePath;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub context: String,
    pub section: String,
    pub version: String,
    files: BTreeSet<String>,
}

fn digest(value: impl Serialize) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(&value).expect("review metadata serializes"),
    ))
}

impl Part {
    pub fn bookmark(&self, gate: Option<&str>, lane: Option<&NodePath>) -> Bookmark {
        // The recorder's version covers both content identities (also
        // for binary files) and both names and modes. Include membership
        // and attribution, but not file list order or a mutable title.
        let mut versions = Vec::with_capacity(self.files.len());
        let mut files = BTreeSet::new();
        for item in &self.files {
            let file = &item.recorded.file;
            versions.push(digest(&item.recorded));
            files.insert(digest(&file.path));
            if let Some(old) = &file.renamed_from {
                files.insert(digest(old));
            }
        }
        versions.sort_unstable();
        Bookmark {
            context: digest((gate, lane.map(NodePath::ids))),
            section: digest(self.path.as_ref().map(NodePath::ids)),
            version: digest(versions),
            files,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BookmarkStatus {
    Unseen,
    Changed,
    Seen,
}

impl Bookmark {
    pub fn status(&self, saved: &[Self]) -> BookmarkStatus {
        let mut moved = false;
        for other in saved.iter().filter(|s| s.context == self.context) {
            if self.section == other.section {
                return if self.version == other.version {
                    BookmarkStatus::Seen
                } else {
                    BookmarkStatus::Changed
                };
            }
            moved |= !self.files.is_disjoint(&other.files);
        }
        if moved {
            BookmarkStatus::Changed
        } else {
            BookmarkStatus::Unseen
        }
    }
}
