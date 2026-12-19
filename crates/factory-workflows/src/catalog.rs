//! Resolve statechart sources before binding any of their references. The
//! registry holds both the effective winner and each explicit namespace.
//! A file is parsed once for both the editor and the frozen run definition.

use crate::{
    BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE, BrukManifest, CatalogDiagnostic, DefinitionOrigin,
    DiagnosticSeverity, ModuleDefinitions, WorkflowInputSpec,
    chart::Document,
    definitions::{resolve_module_directory, sorted_files_with_extensions, validate_module_name},
    registry::{Kind, Registry, parameter_port, sites},
    validate_identifier,
};
use factory_module_api::definitions::{DefinitionBundle, DefinitionKind};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

/// Load shipped charts through the same parser and registry as project files.
pub fn builtins() -> DefinitionBundle {
    DefinitionBundle::new()
        .with_workflow(
            "fix-issue",
            include_str!("../builtins/charts/fix-issue.yaml"),
        )
        .with_workflow(
            "local-feature",
            include_str!("../builtins/charts/local-feature.yaml"),
        )
        .with_workflow(
            "review-pr",
            include_str!("../builtins/charts/review-pr.yaml"),
        )
        .with_composite(
            "fix-until-tests-pass",
            include_str!("../builtins/charts/fix-until-tests-pass.yaml"),
        )
        .with_composite(
            "review-local-change",
            include_str!("../builtins/charts/review-local-change.yaml"),
        )
        .with_composite(
            "review-and-open-pr",
            include_str!("../builtins/charts/review-and-open-pr.yaml"),
        )
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub origin: DefinitionOrigin,
    pub document: Document,
}

impl Entry {
    pub(crate) fn same_revision(&self, other: &Self) -> bool {
        self.origin == other.origin && self.document.source() == other.document.source()
    }

    pub fn canonical_id(&self) -> String {
        self.origin.canonical_id(self.document.id())
    }
    pub fn inputs(&self) -> Vec<WorkflowInputSpec> {
        self.document
            .metadata()
            .inputs
            .iter()
            .map(|(name, p)| WorkflowInputSpec {
                name: name.clone(),
                work_kind: p.r#type.parse().ok(),
                required: p.required,
                default: p.default.as_ref().map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string())
                }),
                description:
                    self.document.authored()["meta"]["bruk"]["inputs"][name]["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
            })
            .collect()
    }

    /// Human-readable location, including for definitions with no disk file.
    fn location(&self, kind: DefinitionKind) -> String {
        self.origin
            .display_path(kind.folder(), &format!("{}.yaml", self.document.id()))
    }
}

#[derive(Clone, Debug, Default)]
struct Layered {
    entries: BTreeMap<String, Entry>,
    effective: BTreeMap<String, String>,
}

impl Layered {
    fn get(&self, reference: &str) -> Option<&Entry> {
        self.entries.get(
            self.effective
                .get(reference)
                .map_or(reference, String::as_str),
        )
    }
    fn insert(&mut self, entry: Entry) -> Result<(), String> {
        let canonical = entry.canonical_id();
        if self.entries.contains_key(&canonical) {
            return Err(format!("Duplicate definition '{canonical}'"));
        }
        self.effective
            .insert(entry.document.id().to_owned(), canonical.clone());
        self.entries.insert(canonical, entry);
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    builtin_workflows_disabled: bool,
    workflows: Layered,
    composites: Layered,
    pub registry: Registry,
    pub diagnostics: Vec<CatalogDiagnostic>,
    pub(crate) unloaded: Vec<crate::UnloadedDefinition>,
}

impl Catalog {
    pub fn workflow(&self, reference: &str) -> Option<&Entry> {
        self.workflows.get(reference)
    }
    pub fn composite(&self, reference: &str) -> Option<&Entry> {
        self.composites.get(reference)
    }
    pub fn workflows(&self) -> impl Iterator<Item = &Entry> {
        self.workflows
            .effective
            .values()
            .map(|key| &self.workflows.entries[key])
    }
    pub fn composites(&self) -> impl Iterator<Item = &Entry> {
        self.composites
            .effective
            .values()
            .map(|key| &self.composites.entries[key])
    }

    /// Registration of enabled module *operations* is independent of loading
    /// definition bundles from those modules.
    pub fn load(
        root: Option<&Path>,
        builtins: &DefinitionBundle,
        modules: &[ModuleDefinitions],
        registry: Registry,
    ) -> Self {
        let mut diagnostic = None;
        let manifest = root
            .map(|root| {
                let path = root.join(BRUK_CONFIG_DIR).join(BRUK_MANIFEST_FILE);
                match BrukManifest::read(&path) {
                    Ok((manifest, _)) => manifest,
                    Err(err) => {
                        diagnostic = Some(problem(path.display().to_string(), err.to_string()));
                        BrukManifest::default()
                    }
                }
            })
            .unwrap_or_default();
        let mut catalog = Self::load_layers(
            root,
            &manifest,
            builtins,
            modules,
            registry,
            std::iter::empty(),
        );
        catalog.diagnostics.extend(diagnostic);
        catalog
    }

    /// Load already-authorized sources from lower to higher precedence.
    /// Never use their provenance paths to open files.
    pub fn from_sources<'a>(
        manifest: &BrukManifest,
        modules: &[ModuleDefinitions],
        registry: Registry,
        sources: impl IntoIterator<Item = (DefinitionKind, DefinitionOrigin, &'a str)>,
    ) -> Self {
        Self::load_layers(None, manifest, &builtins(), modules, registry, sources)
    }

    pub fn all_workflows(&self) -> impl Iterator<Item = &Entry> {
        self.workflows.entries.values()
    }
    pub fn unloaded(&self) -> &[crate::UnloadedDefinition] {
        &self.unloaded
    }

    pub(crate) fn load_layers<'a>(
        root: Option<&Path>,
        manifest: &BrukManifest,
        builtins: &DefinitionBundle,
        modules: &[ModuleDefinitions],
        registry: Registry,
        sources: impl IntoIterator<Item = (DefinitionKind, DefinitionOrigin, &'a str)>,
    ) -> Self {
        let mut catalog = Self {
            builtin_workflows_disabled: !manifest.builtin_workflows,
            registry,
            ..Default::default()
        };
        for kind in [DefinitionKind::Workflow, DefinitionKind::Composite] {
            if kind == DefinitionKind::Workflow && !manifest.builtin_workflows {
                continue;
            }
            for source in builtins.of_kind(kind) {
                catalog.bundle_item(
                    kind,
                    &DefinitionOrigin::BuiltIn,
                    &source.id,
                    Ok(&source.source),
                );
            }
        }
        let dir = root.map(|p| p.join(BRUK_CONFIG_DIR));
        let mut namespaces: BTreeSet<_> = manifest
            .pack_namespaces()
            .chain([crate::PROJECT_NAMESPACE, crate::BUILTIN_NAMESPACE])
            .collect();
        for module in modules {
            let id = module.module_id.as_str();
            if !namespaces.insert(id) {
                catalog.problem(id.into(), "Definition namespace is already in use".into());
                continue;
            }
            let origin = DefinitionOrigin::InstalledModule {
                module_id: id.into(),
                module_name: module.module_name.clone(),
            };
            for kind in [DefinitionKind::Workflow, DefinitionKind::Composite] {
                for (id, source) in module.sources(kind) {
                    catalog.bundle_item(kind, &origin, id, source);
                }
            }
        }
        if let (Some(root), Some(dir)) = (root, dir) {
            for pack in &manifest.modules {
                match validate_module_name(&pack.name)
                    .and_then(|()| resolve_module_directory(root, pack))
                {
                    Ok(directory) => {
                        catalog.directory(&directory, |file_path| DefinitionOrigin::Module {
                            name: pack.name.clone(),
                            source: pack.source.display_source(),
                            file_path,
                        })
                    }
                    Err(e) => catalog.problem(pack.name.clone(), e.to_string()),
                }
            }
            catalog.directory(&dir, |file_path| DefinitionOrigin::Project { file_path });
        }
        for (kind, origin, raw) in sources {
            if !matches!(kind, DefinitionKind::Workflow | DefinitionKind::Composite) {
                continue;
            }
            if let Err(message) = catalog.add(kind, raw, origin.clone(), None) {
                let id =
                    crate::definitions::declared_id(unloaded_kind(kind), raw).unwrap_or_default();
                catalog.refused(kind, &origin, &id, origin.namespace().to_owned(), message);
            }
        }
        catalog.resolve();
        catalog
    }

    fn resolve(&mut self) {
        for (name, canonical) in self
            .composites
            .effective
            .iter()
            .chain(self.composites.entries.keys().map(|k| (k, k)))
        {
            let entry = &self.composites.entries[canonical];
            if !entry.document.metadata().draft
                && let Err(message) = self.registry.composite(name, canonical, &entry.document)
            {
                self.diagnostics
                    .push(problem(entry.location(DefinitionKind::Composite), message));
            }
        }
        let mut errors = Vec::new();
        for (kind, layer) in [
            (DefinitionKind::Composite, &self.composites),
            (DefinitionKind::Workflow, &self.workflows),
        ] {
            for entry in layer.entries.values() {
                if let Err(e) = self.registry.compile(&entry.document) {
                    if entry.document.metadata().draft {
                        continue;
                    }
                    errors.push((
                        kind,
                        entry.origin.clone(),
                        entry.document.id().to_owned(),
                        entry.location(kind),
                        e.to_string(),
                    ));
                }
            }
        }
        for (kind, origin, id, subject, message) in errors {
            self.refused(kind, &origin, &id, subject, message);
        }
    }

    fn problem(&mut self, subject: String, message: String) {
        self.diagnostics.push(problem(subject, message));
    }

    fn bundle_item(
        &mut self,
        kind: DefinitionKind,
        origin: &DefinitionOrigin,
        id: &str,
        source: Result<&str, crate::CatalogError>,
    ) {
        let result = source
            .map_err(|e| e.to_string())
            .and_then(|raw| self.add(kind, raw, origin.clone(), Some(id)));
        if let Err(message) = result {
            let subject = origin.display_path(kind.folder(), &format!("{id}.yaml"));
            self.refused(kind, origin, id, subject, message);
        }
    }

    fn directory(&mut self, root: &Path, origin: impl Fn(PathBuf) -> DefinitionOrigin) {
        for kind in [DefinitionKind::Workflow, DefinitionKind::Composite] {
            for file in sorted_files_with_extensions(&root.join(kind.folder()), &["yaml", "yml"]) {
                let origin = origin(file.clone());
                let raw = fs::read_to_string(&file);
                let result = match &raw {
                    Ok(raw) => self.add(kind, raw, origin.clone(), None),
                    Err(e) => Err(e.to_string()),
                };
                if let Err(message) = result {
                    let id = raw
                        .as_deref()
                        .ok()
                        .and_then(|raw| crate::definitions::declared_id(unloaded_kind(kind), raw))
                        .unwrap_or_else(|| {
                            file.file_stem()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        });
                    self.refused(kind, &origin, &id, file.display().to_string(), message);
                }
            }
        }
    }

    fn refused(
        &mut self,
        kind: DefinitionKind,
        origin: &DefinitionOrigin,
        id: &str,
        subject: String,
        message: String,
    ) {
        self.unloaded.push(crate::UnloadedDefinition {
            kind: unloaded_kind(kind),
            namespace: origin.namespace().into(),
            id: id.into(),
            path: origin.display_path(kind.folder(), &format!("{id}.yaml")),
            reason: format!(
                "Invalid chart {}",
                message
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches('.')
            ),
        });
        self.problem(subject, message);
    }

    fn add(
        &mut self,
        kind: DefinitionKind,
        raw: &str,
        origin: DefinitionOrigin,
        expected: Option<&str>,
    ) -> Result<(), String> {
        let document = Document::parse_draft(raw).map_err(|e| e.to_string())?;
        if !document.metadata().draft {
            document.validate().map_err(|e| e.to_string())?;
        }
        validate_identifier(document.id()).map_err(|e| e.to_string())?;
        if expected.is_some_and(|id| id != document.id()) {
            return Err(format!(
                "Machine id '{}' differs from its bundle id",
                document.id()
            ));
        }
        if !document.metadata().draft {
            validate_parameters(&document)?;
        }
        let entry = Entry { origin, document };
        if kind == DefinitionKind::Workflow {
            self.workflows.insert(entry)
        } else {
            self.composites.insert(entry)
        }
    }
}

fn unloaded_kind(kind: DefinitionKind) -> crate::UnloadedKind {
    match kind {
        DefinitionKind::Workflow => crate::UnloadedKind::Workflow,
        DefinitionKind::Composite => crate::UnloadedKind::Composite,
        _ => unreachable!("chart definitions are workflows and composites"),
    }
}

fn problem(subject: String, message: String) -> CatalogDiagnostic {
    CatalogDiagnostic {
        severity: DiagnosticSeverity::Error,
        subject,
        message,
    }
}

fn validate_parameters(doc: &Document) -> Result<(), String> {
    let meta = doc.metadata();
    for (name, param) in &meta.inputs {
        validate_identifier(name).map_err(|e| e.to_string())?;
        parameter_port(name, param)?;
        if matches!(param.r#type.as_str(), "issue" | "pull_request") && param.default.is_some() {
            return Err(format!("Work input '{name}' cannot have a default"));
        }
    }
    for (name, p) in &meta.outputs {
        validate_identifier(name).map_err(|e| e.to_string())?;
        parameter_port(name, p)?;
        if doc.machine()["output"].get(name).is_none() {
            return Err(format!("Declared output '{name}' is missing from output"));
        }
    }
    // A child's references are local. Resolve this independently of any caller.
    for site in sites(doc.machine()) {
        if site.kind != Kind::Invoke {
            continue;
        }
        if let Some(input) = site.value.get("input") {
            if site.value["src"] == "bruk.agent"
                && let Some(provider) = input["provider"].as_str()
                && factory_types::is_retired_provider(provider)
            {
                return Err(format!(
                    "{}/input/provider: `{provider}` is an agent Bruk no longer offers",
                    site.pointer
                ));
            }
            check_input_names(doc, input, &site.pointer)?;
        }
    }
    Ok(())
}

fn check_input_names(doc: &Document, value: &Value, pointer: &str) -> Result<(), String> {
    for path in crate::expressions::Template::parse(value)?.references() {
        if path.first().is_some_and(|s| s == "inputs")
            && let Some(key) = path.get(1)
            && !doc.metadata().inputs.contains_key(key)
            && key != "run"
        {
            return Err(doc
                .diagnostic(pointer, format!("Unknown input '{key}'"))
                .to_string());
        }
    }
    Ok(())
}

impl Catalog {
    /// A new project draft must not override a lower layer or capture an ID
    /// belonging to a file that failed to load. The checked save also guards
    /// against someone creating the target file after this check.
    fn workflow_id_available(&self, root: &Path, id: &str) -> Result<bool, String> {
        validate_identifier(id).map_err(|e| e.to_string())?;
        if self.workflow(id).is_some()
            || self
                .unloaded
                .iter()
                .any(|u| u.kind == crate::UnloadedKind::Workflow && u.id == id)
        {
            return Ok(false);
        }
        let dir = root
            .join(BRUK_CONFIG_DIR)
            .join(DefinitionKind::Workflow.folder());
        for extension in ["yaml", "yml"] {
            let path = dir.join(format!("{id}.{extension}"));
            match path.symlink_metadata() {
                Ok(_) => return Ok(false),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(format!("{}: {err}", path.display())),
            }
        }
        Ok(true)
    }

    /// JSON is also flow-style YAML. Read the original text through both
    /// parsers so duplicate keys and YAML-only syntax cannot slip through.
    pub fn import_workflow(&self, root: &Path, json: &str) -> Result<Document, String> {
        let value: Value = serde_json::from_str(json).map_err(|e| format!("Invalid JSON: {e}"))?;
        let doc = Document::parse(json).map_err(|e| format!("Invalid workflow: {e}"))?;
        if doc.authored() != &value {
            return Err("Cannot preserve this JSON definition in project YAML".into());
        }
        validate_parameters(&doc)?;
        // A missing composite or module can be supplied in the destination.
        // Other unsupported charts (e.g. inline code) are not importable.
        if let Err(err) = self.registry.compile(&doc) {
            let missing = doc
                .machine()
                .pointer(&err.pointer)
                .and_then(Value::as_str)
                .is_some_and(|src| {
                    err.pointer.ends_with("/src")
                        && (src.starts_with("composite/") || src.starts_with("module/"))
                        && self.registry.resolve(src).is_err()
                });
            if !missing {
                return Err(format!("Unsupported workflow: {err}"));
            }
        }
        if !self.workflow_id_available(root, doc.id())? {
            return Err(format!(
                "Workflow ID or filename '{}' is already in use. Change the id in the JSON before importing.",
                doc.id()
            ));
        }
        self.save_new_draft(root, &doc)
    }

    pub fn duplicate_workflow(&self, root: &Path, source: &Document) -> Result<Document, String> {
        let mut n = 1;
        loop {
            let mut id = format!("{}-copy", source.id());
            let mut name = format!("{} copy", source.metadata().name);
            if n > 1 {
                id.push_str(&format!("-{n}"));
                name.push_str(&format!(" {n}"));
            }
            if !self.workflow_id_available(root, &id)?
                || self
                    .all_workflows()
                    .any(|e| e.document.metadata().name.eq_ignore_ascii_case(&name))
            {
                n += 1;
                continue;
            }
            let doc = source
                .set("/id", Value::String(id))
                .and_then(|d| d.set("/meta/bruk/name", Value::String(name)))
                .map_err(|e| e.to_string())?;
            return self.save_new_draft(root, &doc);
        }
    }

    fn save_new_draft(&self, root: &Path, doc: &Document) -> Result<Document, String> {
        let draft = doc
            .set("/meta/bruk/draft", Value::Bool(true))
            .map_err(|e| e.to_string())?;
        if !draft.metadata().draft {
            return Err("Cannot set the draft flag. Check the workflow metadata.".into());
        }
        self.save_project(root, DefinitionKind::Workflow, None, &draft)?;
        Ok(draft)
    }

    /// Editing a lower layer creates a project override. An existing project
    /// document keeps its original filename and the opened source revision.
    pub fn save_project(
        &self,
        root: &Path,
        kind: DefinitionKind,
        original: Option<&Entry>,
        edited: &Document,
    ) -> Result<PathBuf, String> {
        if !matches!(kind, DefinitionKind::Workflow | DefinitionKind::Composite) {
            return Err("Expected a workflow or composite".into());
        }
        validate_identifier(edited.id()).map_err(|e| e.to_string())?;
        if !edited.metadata().draft {
            validate_parameters(edited)?;
            if kind == DefinitionKind::Workflow {
                self.freeze_entry(&Entry {
                    origin: original.map_or(DefinitionOrigin::BuiltIn, |e| e.origin.clone()),
                    document: edited.clone(),
                })?;
            } else {
                self.registry.compile(edited).map_err(|e| e.to_string())?;
            }
        }
        // The checked write below guards the destination. Also guard the
        // source when a pack or module changed, or a project override appeared
        // under a different filename while the editor was open.
        if kind == DefinitionKind::Workflow
            && let Some(original) = original
            && self
                .workflow(edited.id())
                .is_none_or(|current| !current.same_revision(original))
        {
            return Err(format!(
                "Workflow '{}' changed outside the editor. Reload the project.",
                edited.id()
            ));
        }
        let dir = root.join(BRUK_CONFIG_DIR).join(kind.folder());
        let (path, expected) = match original {
            Some(Entry {
                origin: DefinitionOrigin::Project { file_path },
                document,
            }) => {
                if file_path.parent() != Some(dir.as_path()) {
                    return Err("Definition is outside this project".into());
                }
                (file_path.clone(), Some(document.source()))
            }
            _ => (dir.join(format!("{}.yaml", edited.id())), None),
        };
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        edited
            .save_checked(&path, expected)
            .map_err(|e| e.to_string())?;
        Ok(path)
    }
}

impl crate::WorkflowDef {
    /// Launch metadata for the picker, project settings and queue. Execution
    /// always uses the separately frozen definition closure.
    pub fn from_chart(doc: &Document, origin: DefinitionOrigin) -> Self {
        let meta = doc.metadata();
        Self {
            id: doc.id().to_owned(),
            origin,
            name: if meta.name.is_empty() {
                doc.id().to_owned()
            } else {
                meta.name.clone()
            },
            description: doc.authored()["description"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            draft: meta.draft,
            inputs: meta
                .inputs
                .iter()
                .map(|(name, p)| {
                    (
                        name.clone(),
                        crate::definitions::InputParamDef {
                            r#type: p.r#type.clone(),
                            required: p.required,
                            default: p.default.as_ref().map(|v| {
                                v.as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| v.to_string())
                            }),
                            description:
                                doc.authored()["meta"]["bruk"]["inputs"][name]["description"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                        },
                    )
                })
                .collect(),
            max_parallel_steps: meta.max_parallel_steps,
            max_concurrent_subagents: meta.max_concurrent_subagents,
            source: doc.source().into(),
        }
    }

    pub fn from_frozen(frozen: &crate::frozen::Frozen) -> Result<Self, String> {
        frozen.validate()?;
        let doc = frozen.workflow.document()?;
        let (owner, _) = frozen
            .workflow
            .canonical_id
            .split_once('/')
            .ok_or("Missing workflow namespace")?;
        let origin = match owner {
            "builtin" => DefinitionOrigin::BuiltIn,
            "project" => DefinitionOrigin::Project {
                file_path: Default::default(),
            },
            name => DefinitionOrigin::Module {
                name: name.into(),
                file_path: Default::default(),
                source: String::new(),
            },
        };
        Ok(Self::from_chart(&doc, origin))
    }
}

impl Catalog {
    pub(crate) fn populate(
        &self,
        workflows: &mut BTreeMap<String, crate::WorkflowDef>,
        effective_workflows: &mut BTreeMap<String, String>,
        composites: &mut BTreeMap<String, crate::CompositeDef>,
        effective_composites: &mut BTreeMap<String, String>,
    ) {
        *workflows = self
            .workflows
            .entries
            .iter()
            .map(|(id, e)| {
                (
                    id.clone(),
                    crate::WorkflowDef::from_chart(&e.document, e.origin.clone()),
                )
            })
            .collect();
        *effective_workflows = self.workflows.effective.clone();
        *composites = self
            .composites
            .entries
            .iter()
            .map(|(id, e)| {
                (
                    id.clone(),
                    crate::CompositeDef::from_chart(&e.document, e.origin.clone()),
                )
            })
            .collect();
        *effective_composites = self.composites.effective.clone();
        // Keep authored documents available to the editor, while excluding
        // refused files from the launch picker.
        for rejected in &self.unloaded {
            let key = format!("{}/{}", rejected.namespace, rejected.id);
            if rejected.kind == crate::UnloadedKind::Workflow
                && self
                    .workflows
                    .entries
                    .get(&key)
                    .is_some_and(|e| e.location(DefinitionKind::Workflow) == rejected.path)
            {
                workflows.remove(&key);
                effective_workflows.retain(|_, id| *id != key);
            } else if rejected.kind == crate::UnloadedKind::Composite
                && self
                    .composites
                    .entries
                    .get(&key)
                    .is_some_and(|e| e.location(DefinitionKind::Composite) == rejected.path)
            {
                composites.remove(&key);
                effective_composites.retain(|_, id| *id != key);
            }
        }
    }
}

impl Catalog {
    /// Bind a standalone authored workflow against this catalog's composite
    /// and operation registry. No other workflow definition is consulted.
    pub fn freeze_document(
        &self,
        workflow: &crate::WorkflowDef,
    ) -> Result<crate::frozen::Frozen, String> {
        if self.builtin_workflows_disabled && workflow.origin == DefinitionOrigin::BuiltIn {
            return Err("Built-in workflows are disabled for this project".into());
        }
        let document = workflow.document()?;
        validate_parameters(&document)?;
        if document.id() != workflow.id {
            return Err("The launch ID does not match the chart".into());
        }
        self.freeze_entry(&Entry {
            origin: workflow.origin.clone(),
            document,
        })
    }
}
