use super::*;

#[test]
fn manual_and_launch_checks_agree_on_bad_targets() {
    for raw in [
        "id: m\nstates: {a: {}}",
        "id: m\ninitial: a\nstates: {a: {always: {target: nowhere}}}",
        "id: m\ninitial: a\nstates: {a: {id: shared}, b: {id: shared}}",
        "id: m\ninitial: a\nstates: {a: {always: {target: [a,a]}}}",
    ] {
        let doc = Document::parse_draft(raw).unwrap();
        let registry = Registry::default();
        let view = Projection::build(&doc, &registry);
        assert!(view.validate().is_err(), "{raw}");
        assert!(registry.compile(&doc).is_err());
    }
}
