//! One source revision and selection for the canvas and YAML views. A
//! malformed YAML buffer stays visible while the last parsed canvas is
//! retained, but cannot be saved or launched until repaired.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use factory_module_api::definitions::DefinitionKind;
use serde_json::Value;

use crate::{
    DefinitionOrigin, NodePath,
    catalog::{Catalog, Entry},
    projection::Projection,
    registry::Registry,
};

use super::{Diagnostic, Document, ExportFormat, History};

mod regions;
mod states;
#[cfg(test)]
mod tests;
mod transitions;
mod words;

#[derive(Debug, Clone)]
pub struct Editor {
    history: History,
    opened: Option<Arc<Entry>>,
    registry: Arc<Registry>,
    projection: Arc<Projection>,
    unparsed: Option<(String, Diagnostic)>,
    selected: NodePath,
}

impl Editor {
    pub fn open(entry: &Entry, registry: &Registry) -> Self {
        let mut editor = Self::new(entry.document.clone(), registry);
        editor.opened = Some(Arc::new(entry.clone()));
        editor
    }

    pub fn new(document: Document, registry: &Registry) -> Self {
        Self {
            projection: Arc::new(Projection::build(&document, registry)),
            registry: Arc::new(registry.clone()),
            history: History::new(document),
            opened: None,
            unparsed: None,
            selected: NodePath::new(),
        }
    }

    pub fn document(&self) -> &Document {
        self.history.current()
    }
    pub fn projection(&self) -> &Projection {
        &self.projection
    }
    pub fn registry(&self) -> &Registry {
        &self.registry
    }
    pub fn origin(&self) -> Option<&DefinitionOrigin> {
        self.opened.as_ref().map(|e| &e.origin)
    }
    pub fn selected(&self) -> &NodePath {
        &self.selected
    }

    pub fn select(&mut self, path: &NodePath) {
        if self.projection.state(path).is_some() {
            self.selected = path.clone();
        }
    }

    /// The deepest affected state owns the field's canvas marker.
    pub fn owner(&self, pointer: &str) -> &NodePath {
        self.projection
            .states
            .iter()
            .rev()
            .find(|state| {
                pointer
                    .strip_prefix(&state.pointer)
                    .is_some_and(|s| s.is_empty() || s.starts_with('/'))
            })
            .map(|s| &s.path)
            .unwrap_or(&self.selected)
    }

    pub fn source(&self) -> &str {
        self.unparsed
            .as_ref()
            .map_or_else(|| self.document().source(), |s| s.0.as_str())
    }

    /// A broken YAML buffer leaves the previous document available to the
    /// canvas. Never export that stale revision in place of the current text.
    pub fn export_json(&self, format: ExportFormat) -> Result<Value, Diagnostic> {
        if let Some((_, error)) = &self.unparsed {
            return Err(error.clone());
        }
        self.document().export_json(format)
    }

    /// Compare with the saved revision, even while editing invalid YAML.
    pub fn based_on(&self, entry: &Entry) -> bool {
        self.opened
            .as_ref()
            .is_some_and(|saved| saved.same_revision(entry))
    }

    pub fn dirty(&self) -> bool {
        self.opened
            .as_ref()
            .is_none_or(|entry| entry.document.source() != self.source())
    }

    pub fn can_run(&self) -> bool {
        !self.dirty() && !self.document().metadata().draft && self.errors().is_empty()
    }

    pub fn errors(&self) -> &[Diagnostic] {
        if let Some((_, err)) = &self.unparsed {
            return std::slice::from_ref(err);
        }
        &self.projection.errors
    }

    pub fn warnings(&self) -> &[Diagnostic] {
        if self.unparsed.is_some() {
            return &[];
        }
        &self.projection.warnings
    }

    pub fn replace_source(&mut self, text: &str) -> Result<(), Diagnostic> {
        match Document::parse_draft(text) {
            Ok(doc) => {
                self.unparsed = None;
                self.edit(|_| Ok(doc))
            }
            Err(err) => {
                self.unparsed = Some((text.into(), err.clone()));
                Err(err)
            }
        }
    }

    pub fn edit(
        &mut self,
        apply: impl FnOnce(&Document) -> Result<Document, Diagnostic>,
    ) -> Result<(), Diagnostic> {
        if let Some((_, err)) = &self.unparsed {
            return Err(err.clone());
        }
        self.history.edit(apply)?;
        self.refresh();
        Ok(())
    }

    pub fn set(&mut self, pointer: &str, value: Value) -> Result<(), Diagnostic> {
        self.edit(|doc| doc.set(pointer, value))
    }

    pub fn delete(&mut self, pointer: &str) -> Result<(), Diagnostic> {
        self.edit(|doc| doc.delete(pointer))
    }

    pub fn can_undo(&self) -> bool {
        self.unparsed.is_some() || self.history.can_undo()
    }
    pub fn can_redo(&self) -> bool {
        self.unparsed.is_none() && self.history.can_redo()
    }

    pub fn undo(&mut self) {
        if self.unparsed.take().is_none() {
            self.history.undo();
            self.refresh();
        }
    }

    pub fn redo(&mut self) {
        if self.unparsed.is_none() {
            self.history.redo();
            self.refresh();
        }
    }

    /// Recheck with current implementations after modules or packs change.
    pub fn revalidate(&mut self, registry: &Registry) {
        self.registry = Arc::new(registry.clone());
        self.refresh();
    }

    fn refresh(&mut self) {
        self.projection = Arc::new(Projection::build(self.document(), &self.registry));
        while !self.selected.is_empty() && self.projection.state(&self.selected).is_none() {
            self.selected.pop();
        }
    }

    pub fn save(
        &mut self,
        root: &Path,
        catalog: &Catalog,
        kind: DefinitionKind,
    ) -> Result<PathBuf, Diagnostic> {
        self.revalidate(&catalog.registry);
        if let Some((_, err)) = &self.unparsed {
            return Err(err.clone());
        }
        if !self.document().metadata().draft {
            self.projection.validate()?;
        }
        let path = catalog
            .save_project(root, kind, self.opened.as_deref(), self.document())
            .map_err(|e| self.document().diagnostic("", e))?;
        self.opened = Some(Arc::new(Entry {
            origin: DefinitionOrigin::Project {
                file_path: path.clone(),
            },
            document: self.document().clone(),
        }));
        Ok(path)
    }
}
