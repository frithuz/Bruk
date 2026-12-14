//! Expected values for the executable's stdio tests. Only the test
//! client uses this program. The app never loads a generated index.
use factory_manual::{PAGES, search};
use serde_json::{Value, json};

fn main() {
    let pages: Vec<_> = PAGES
        .iter()
        .map(|p| {
            let children: Vec<_> = p.children().map(|child| child.id).collect();
            let headings: Vec<_> = p
                .headings
                .iter()
                .map(|h| {
                    json!([
                        h.id,
                        h.section.start,
                        h.section.end,
                        p.reference(Some(h.id))
                    ])
                })
                .collect();
            json!({
                "id": p.id,
                "uri": p.uri,
                "markdown": p.markdown,
                "children": children,
                "headings": headings,
            })
        })
        .collect();
    let mut queries = json!({});
    for query in std::env::args().skip(1) {
        let hits: Vec<_> = search(&query, 8)
            .iter()
            .map(|h| json!([h.page.id, h.heading.id, h.excerpt]))
            .collect();
        queries[query] = Value::Array(hits);
    }
    println!("{}", json!({"pages": pages, "queries": queries}));
}
