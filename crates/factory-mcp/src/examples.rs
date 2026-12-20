use crate::operations::OFFLINE;
use crate::server::Help;
use factory_workflows::chart::Document;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::LazyLock;

pub fn register(help: &mut Help) {
    help.add(
        "get_example",
        "Retrieve exact, inert example YAML and declared inputs by ID.",
        get,
    );
    help.add(
        "list_examples",
        "Find complete examples by topic or kind (manual, workflow, composite).",
        list,
    );
}

struct Example {
    id: String,
    kind: &'static str,
    topic: String,
    source: Value,
    doc: Document,
}
impl Example {
    fn summary(&self) -> Value {
        let purpose = self.doc.authored()["description"]
            .as_str()
            .unwrap_or_else(|| {
                let name = &self.doc.metadata().name;
                if name.is_empty() { &self.topic } else { name }
            });
        json!({
            "id": self.id,
            "kind": self.kind,
            "topic": self.topic,
            "purpose": purpose,
            "source": self.source
        })
    }
}
static EXAMPLES: LazyLock<Vec<Example>> = LazyLock::new(|| {
    let mut all = vec![];
    for p in factory_manual::PAGES.iter() {
        for (lang, range) in &p.fences {
            let yaml = &p.markdown[range.clone()];
            if lang != "yaml" || !yaml.starts_with("id: ") || !yaml.contains("\nstates:") {
                continue;
            }
            let doc = Document::parse(yaml).expect("valid manual example");
            let h = p.context(range.start).pop().unwrap();
            all.push(Example {
                id: format!("manual/{}/{}", p.id, doc.id()),
                kind: "manual",
                topic: h.text.clone(),
                source: json!({"page_id": p.id, "section_id": h.id, "uri": p.uri}),
                doc,
            });
        }
    }
    for (kind, entry) in OFFLINE
        .workflows()
        .map(|e| ("workflow", e))
        .chain(OFFLINE.composites().map(|e| ("composite", e)))
    {
        all.push(Example {
            id: format!("{kind}/{}", entry.canonical_id()),
            kind,
            topic: entry.document.metadata().name.clone(),
            source: json!({"definition_id": entry.canonical_id()}),
            doc: entry.document.clone(),
        });
    }
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
});

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Filter {
    kind: Option<String>,
    topic: Option<String>,
}
fn list(a: Filter) -> Result<Value, &'static str> {
    let q = a.topic.unwrap_or_default().to_lowercase();
    let examples = EXAMPLES
        .iter()
        .filter(|e| a.kind.as_deref().is_none_or(|k| k == e.kind))
        .map(Example::summary)
        .filter(|e| e.to_string().to_lowercase().contains(&q))
        .collect::<Vec<_>>();
    Ok(json!({"examples": examples}))
}

#[test]
fn shipped_examples_bind() {
    use factory_workflows::{DefinitionOrigin, WorkflowDef};
    assert!(EXAMPLES.windows(2).all(|pair| pair[0].id != pair[1].id));
    assert_eq!(EXAMPLES.iter().filter(|e| e.kind == "manual").count(), 12);
    assert!(OFFLINE.diagnostics.is_empty());
    for e in EXAMPLES.iter().filter(|e| e.kind != "composite") {
        OFFLINE
            .freeze_document(&WorkflowDef::from_chart(
                &e.doc,
                DefinitionOrigin::Project {
                    file_path: Default::default(),
                },
            ))
            .unwrap();
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Lookup {
    id: String,
}

fn get(a: Lookup) -> Result<Value, &'static str> {
    use factory_workflows::registry::{Kind, sites};
    let e = EXAMPLES
        .iter()
        .find(|e| e.id == a.id)
        .ok_or("Unknown example ID. Use list_examples.")?;
    let mut result = e.summary();
    result["yaml"] = json!(e.doc.source());
    result["inputs"] = json!(e.doc.metadata().inputs);
    result["operations"] = json!(
        sites(e.doc.machine())
            .into_iter()
            .filter(|s| s.kind == Kind::Invoke)
            .map(|s| &s.value["src"])
            .collect::<Vec<_>>()
    );
    Ok(result)
}
