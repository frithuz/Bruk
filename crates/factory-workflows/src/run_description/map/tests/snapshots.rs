//! Human-readable geometry. Include full paths so reused composite
//! jobs and identically named reviewers remain distinguishable.
use super::*;
use std::fmt::Write;

fn describe(p: &Plan, l: &Layout) -> String {
    let mut lines = String::new();
    writeln!(lines, "{:.0} × {:.0}  {:?}", l.width, l.height, l.simple).unwrap();
    let point = |p: Point| format!("{:.0},{:.0}", p.x, p.y);
    for station in &l.stations {
        let StepKey::Path(path) = &p.stops[station.id].key else {
            panic!()
        };
        writeln!(lines, "  {}  {}", point(station.circle.center()), path).unwrap();
    }
    for t in &l.tracks {
        writeln!(
            lines,
            "  {:?}  {}",
            t.source,
            t.points
                .iter()
                .copied()
                .map(point)
                .collect::<Vec<_>>()
                .join(if t.arrow { " → " } else { " — " })
        )
        .unwrap();
    }
    for c in &l.captions {
        writeln!(lines, "  {}  {}", point(c.bounds.center()), c.text).unwrap();
    }
    lines
}

#[test]
fn review_the_saved_layouts() {
    let mut diagrams = BTreeMap::new();
    let sources = crate::catalog::builtins();
    for w in sources.workflows {
        let id = Document::parse(&w.source).unwrap().id().to_owned();
        let key = format!("builtin/{id}");
        diagrams.insert(key.clone(), saved(&key));
    }
    for w in sources.composites {
        let id = Document::parse(&w.source).unwrap().id().to_owned();
        diagrams.insert(format!("composite/{id}"), drawn(&w.source));
    }
    for name in ["project/implement-feature", "project/pr-mergeability"] {
        diagrams.insert(name.to_owned(), saved(name));
    }
    diagrams.insert(
        "composite/mergeability".to_owned(),
        drawn(include_str!(
            "../../../../../../.agents/bruk/composites/mergeability.yaml"
        )),
    );
    let mut snapshot = String::new();
    for (name, diagram) in diagrams {
        let p = plan(diagram);
        for width in [316., 560., 880., 1200.] {
            let layout = p.layout(Metrics::new(width), &BTreeSet::new());
            verify(&layout);
            if width == 880. {
                writeln!(snapshot, "{name}\n{}", describe(&p, &layout)).unwrap();
            }
        }
    }
    assert_eq!(snapshot.trim_end(), include_str!("routes.txt").trim_end());
}
