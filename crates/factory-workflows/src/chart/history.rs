use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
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
        let problem = |error: io::Error| {
            self.diagnostic("", format!("could not save {}: {error}", path.display()))
        };
        let conflict = || {
            self.diagnostic(
                "",
                format!(
                    "{} changed outside the editor. Your edits are still open.",
                    path.display()
                ),
            )
        };
        let verify = || match fs::read_to_string(path) {
            Ok(current) if expected_source == Some(current.as_str()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound && expected_source.is_none() => Ok(()),
            Ok(_) => Err(conflict()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(conflict()),
            Err(e) => Err(problem(e)),
        };
        verify()?;
        if expected_source == Some(self.source()) {
            return Ok(());
        }
        let tmp = path.with_file_name(format!(".bruk-{}.tmp", uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(problem)?;
        let result = (|| {
            file.write_all(self.source.as_bytes()).map_err(problem)?;
            if expected_source.is_some() {
                file.set_permissions(fs::metadata(path).map_err(problem)?.permissions())
                    .map_err(problem)?;
            }
            file.sync_all().map_err(problem)?;
            drop(file);
            verify()?;
            if expected_source.is_some() {
                fs::rename(&tmp, path).map_err(problem)
            } else {
                fs::hard_link(&tmp, path).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        conflict()
                    } else {
                        problem(e)
                    }
                })
            }
        })();
        if result.is_err() || expected_source.is_none() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}
