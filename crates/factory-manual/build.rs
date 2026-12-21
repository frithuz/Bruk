#[path = "src/links.rs"]
mod links;
#[path = "src/parse.rs"]
mod parse;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write,
    fs,
    path::Path,
};

fn collect(root: &Path, dir: &Path, pages: &mut BTreeMap<String, parse::Parsed>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let path = entry.path();
        if kind.is_dir() {
            collect(root, &path, pages);
        } else if kind.is_file()
            && path.extension().is_some_and(|e| e == "md")
            && entry.file_name() != "AGENTS.md"
        {
            let file = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.len() <= 128 * 1024, "Page too large: {file}");
            let page = parse::parse(&text).unwrap_or_else(|error| panic!("{file}: {error}"));
            pages.insert(file, page);
        }
    }
}

fn id(file: &str) -> &str {
    if file == "README.md" {
        "index"
    } else {
        file.strip_suffix("/README.md")
            .unwrap_or_else(|| file.strip_suffix(".md").unwrap())
    }
}

fn emit(
    file: &str,
    parent: Option<&str>,
    pages: &BTreeMap<String, parse::Parsed>,
    seen: &mut BTreeSet<String>,
    code: &mut String,
) {
    let p = &pages[file];
    let key = id(file);
    assert!(seen.insert(key.to_owned()), "Duplicate manual ID {key}");
    // Module guide page IDs start with `module:`. Keep bundled IDs out of that namespace.
    assert!(
        !key.contains(':'),
        "Manual file names cannot contain ':': {file}"
    );
    let fences = &p.fences;
    let links = &p.links;
    writeln!(code,r#"Bundled{{id:{key:?},source:{file:?},parent:{parent:?}, markdown:include_str!(concat!(env!("CARGO_MANIFEST_DIR"),"/../../man/{file}")), fences:&{fences:?}, links:&{links:?}, headings:&{:?}}},"#,p.headings).unwrap();

    // The first direct link in the folder index determines a child's position.
    if !file.ends_with("README.md") {
        return;
    }
    let dir = file.strip_suffix("README.md").unwrap();
    let mut children = BTreeSet::new();
    for link in links {
        let Some(child) = links::relative(file, link.split('#').next().unwrap()) else {
            continue;
        };
        if child != file
            && pages.contains_key(&child)
            && id(&child)
                .strip_prefix(dir)
                .is_some_and(|s| !s.contains('/'))
            && children.insert(child.clone())
        {
            emit(&child, Some(key), pages, seen, code)
        }
    }
}

fn main() {
    let root = Path::new("../../man");
    println!("cargo:rerun-if-changed=../../man");
    println!("cargo:rerun-if-changed=src");
    let mut pages = BTreeMap::new();
    collect(root, root, &mut pages);
    for (file, p) in &pages {
        for link in &p.links {
            let (path, anchor) = link.split_once('#').unwrap_or((link, ""));
            if let Some(target) = links::relative(file, path) {
                assert!(
                    pages.get(&target).is_some_and(
                        |p| anchor.is_empty() || p.headings.iter().any(|h| h.id == anchor)
                    ),
                    "Broken manual link in {file}: {link}"
                );
            }
        }
    }
    let mut code = String::from("static BUNDLED: &[Bundled] = &[\n");
    let mut seen = BTreeSet::new();
    emit("README.md", None, &pages, &mut seen, &mut code);
    assert_eq!(
        seen.len(),
        pages.len(),
        "Unreachable or duplicate page: {:?}",
        pages
            .keys()
            .filter(|k| !seen.contains(id(k)))
            .collect::<Vec<_>>()
    );
    code.push_str("];");
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("manual.rs"),
        code,
    )
    .unwrap();
}
