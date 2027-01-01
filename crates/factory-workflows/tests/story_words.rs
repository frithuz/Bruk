//! Test the author's words against the same diagram the runner captures.
use factory_workflows::{
    catalog,
    chart::{Document, diagram::Diagram},
    projection::Projection,
    registry::Registry,
};

fn check_words(doc: &Document, registry: &Registry) -> Diagram {
    let view = Projection::build(doc, registry);
    let diagram = Diagram::build(doc, &view);
    assert!(
        !view
            .warnings
            .iter()
            .any(|d| d.message.ends_with("has no part")),
        "{:?}",
        view.warnings
    );
    for card in &diagram.cards {
        let key = format!("{}/{}", doc.id(), card.path);
        if !card.invocations.is_empty() {
            assert!(
                card.story.doing.is_some()
                    && card.story.done.is_some()
                    && card.story.next.is_some(),
                "Missing step wording at {key}"
            );
        }
        for edge in &card.edges {
            if edge.guard.is_some() {
                assert!(edge.note.is_some(), "Missing route note at {key}");
                assert_ne!(edge.route_words(), Some("Depending on the result"), "{key}");
            }
        }
    }
    diagram
}

#[test]
fn builtins_explain_each_operation_and_conditional_route() {
    let builtins = catalog::builtins();
    for source in builtins.workflows.iter().chain(&builtins.composites) {
        let doc = Document::parse(&source.source).unwrap();
        let diagram = check_words(&doc, &Registry::default());
        if doc.id() == "local-feature" {
            assert_eq!(diagram.parts().len(), 4);
        } else {
            assert_eq!(diagram.parts(), [None]);
        }
    }
}
