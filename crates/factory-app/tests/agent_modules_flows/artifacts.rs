use super::*;
use factory_module_api::artifact::{
    Contribution, Delivery, Destination, Exporter, Outcome, Reader,
};

struct Archive;

impl Module for Archive {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("test.archive"), "Test archive", "1")
            .with_capability(Capability::ArtifactExport)
            .with_artifact_exporter(Contribution {
                version: 1,
                contents: true,
            })
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Self))
    }
}

impl Exporter for Archive {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Some(Destination {
            id: "sample".into(),
            label: "Local archive".into(),
            endpoint: None,
        }))
    }
    fn export(
        &self,
        _: &ModuleContext,
        _: &Delivery,
        _: Option<Arc<dyn Reader>>,
        _: &CancelToken,
    ) -> Outcome {
        panic!("reviewing access cannot publish a file")
    }
}

#[test]
fn artifact_consent_is_staged_per_project_and_history_needs_an_action() {
    let _modules = with_modules(vec![Arc::new(FakeModule(Fake::ready())), Arc::new(Archive)]);
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("factory.db");
    let db = ProjectDatabase::open(&path).unwrap();
    for project in ["Alpha", "Beta"] {
        let repo = temp.path().join(project);
        std::fs::create_dir(&repo).unwrap();
        db.register_project(project, repo, "main", "").unwrap();
    }
    drop(db);
    let mut app = open_module_page(path);
    app.press("id:prefs-tab-modules").unwrap();
    app.wait_for_within("id:prefs-module-row-test-archive", WAIT)
        .unwrap();
    app.press("id:prefs-module-row-test-archive").unwrap();
    app.press("id:prefs-module-test-archive-switch").unwrap();
    let first = "id:prefs-module-test-archive-artifact-project-1";
    let second = "id:prefs-module-test-archive-artifact-project-2";
    app.wait_for_within(first, WAIT).unwrap();
    app.wait_for("Inventory and optional file contents")
        .unwrap();
    app.wait_until_idle().unwrap();
    app.press(first).unwrap();
    app.wait_for_within("Local archive", WAIT).unwrap();
    app.wait_for("Inventory only · Individual sends only")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-text")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-contents")
        .unwrap();
    app.press("id:prefs-module-test-archive-artifact-automatic")
        .unwrap();
    app.wait_for("Inventory and original files · New versions automatically")
        .unwrap();
    let revoke = "id:prefs-module-test-archive-artifact-revoke";
    assert!(!app.screen().matches(revoke).unwrap());
    app.press("id:prefs-module-test-archive-artifact-approve")
        .unwrap();
    app.wait_for_within(revoke, WAIT).unwrap();
    app.press("id:prefs-module-test-archive-artifact-history")
        .unwrap();
    app.wait_for_within("No matching versions.", WAIT).unwrap();
    app.press(second).unwrap();
    app.wait_for_within("Inventory only · Individual sends only", WAIT)
        .unwrap();
    assert!(!app.screen().matches(revoke).unwrap());
    app.press(first).unwrap();
    app.wait_for_within(revoke, WAIT).unwrap();
    app.press(revoke).unwrap();
    app.wait_for_within("Inventory only · Individual sends only", WAIT)
        .unwrap();
    assert!(!app.screen().matches(revoke).unwrap());
}
