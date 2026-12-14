use super::*;
use factory_module_api::definitions::DefinitionBundle;

pub(super) struct Kit;

fn bundle() -> DefinitionBundle {
    let chart =
        "id: check\nmeta: {bruk: {name: Check}}\ninitial: done\nstates: {done: {type: final}}\n";
    DefinitionBundle::new()
        .with_agent(
            "review",
            "---\nprovider: claude\n---\nReview this change.\n",
        )
        .with_composite("check", chart)
        .with_workflow("check", chart)
        .with_skill("notes", "Keep a list of findings.\n")
}

impl Module for Kit {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.kit"), "Kit", "1")
            .with_definitions(bundle().manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        Some(bundle())
    }
}

pub(super) fn parity() {
    let builtin = tempfile::tempdir().unwrap();
    let direct = ModuleHost::start(ModuleHostConfig::new(builtin.path()), vec![Arc::new(Kit)]);
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()),
        vec![],
    ));
    install(&host, root.path(), "definitions-peer", &Kit);
    start_peer(&host);
    assert_eq!(direct.definitions(), [(Kit.manifest(), bundle())]);
    assert_eq!(host.definitions(), direct.definitions());
    host.set_package_enabled(&Kit.manifest().id, false).unwrap();
    assert!(host.definitions().is_empty());
}
