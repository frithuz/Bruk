use crate::server::Help;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn register(help: &mut Help) {
    help.add(
        "search_docs",
        "Search installed manual sections. Returns ranked citations and excerpts.",
        search,
    );
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Search {
    #[schemars(length(min = 1, max = 256))]
    query: String,
    #[schemars(range(min = 1, max = 25))]
    limit: Option<usize>,
}

fn search(a: Search) -> Result<Value, &'static str> {
    let limit = a.limit.unwrap_or(8);
    if a.query.trim().is_empty() || a.query.chars().count() > 256 || !(1..=25).contains(&limit) {
        return Err("Use 1–256 characters and a limit of 1–25.");
    }
    let matches=factory_manual::search(&a.query,limit).into_iter().map(|h|json!({
 "title":h.page.title,"page_id":h.page.id,"uri":h.page.uri,"section_id":h.heading.id,"heading":h.heading.text,"excerpt":h.excerpt
 })).collect::<Vec<_>>();
    Ok(json!({"matches":matches}))
}
