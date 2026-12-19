use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::{Diagnostic, Document};

/// Undo and redo keep exact source versions, including comments, alongside
/// the parsed indexes used by the editor. One gesture can group many edits.
#[derive(Debug, Clone)]
pub struct History {
    current: Arc<Document>,
    past: VecDeque<Arc<Document>>,
    future: Vec<Arc<Document>>,
}

impl History {
    pub fn new(doc: Document) -> Self {
        Self {
            current: Arc::new(doc),
            past: VecDeque::new(),
            future: vec![],
        }
    }

    pub fn current(&self) -> &Document {
        &self.current
    }

    pub fn edit(
        &mut self,
        apply: impl FnOnce(&Document) -> Result<Document, Diagnostic>,
    ) -> Result<(), Diagnostic> {
        let next = apply(self.current())?;
        if next.source != self.current.source {
            self.past
                .push_back(std::mem::replace(&mut self.current, Arc::new(next)));
            if self.past.len() > 100 {
                self.past.pop_front();
            }
            self.future.clear();
        }
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(previous) = self.past.pop_back() {
            self.future
                .push(std::mem::replace(&mut self.current, previous));
        }
    }

    pub fn redo(&mut self) {
        if let Some(next) = self.future.pop() {
            self.past
                .push_back(std::mem::replace(&mut self.current, next));
        }
    }
}

impl Document {
    /// Compare the actual opened bytes, never the execution digest. An
    /// override or new file (`None`) must not overwrite an existing file.
    pub fn save_checked(
        &self,
        path: &Path,
        expected_source: Option<&str>,
    ) -> Result<(), Diagnostic> {
        if !self.metadata.draft {
            self.validate()?;
        }
        crate::source::write_checked(path, expected_source, self.source()).map_err(|error| {
            let message = if error.kind() == io::ErrorKind::AlreadyExists {
                format!(
                    "{} changed outside the editor. Your edits are still open.",
                    path.display()
                )
            } else {
                format!("could not save {}: {error}", path.display())
            };
            self.diagnostic("", message)
        })
    }
}
