//! The build's CycloneDX inventory. cargo-about selects the third-party packages and licenses.
//! Cargo supplies their edges and the SHA-256 of each registry archive. Never publish Cargo's
//! path-qualified package IDs, which include the builder's home directory.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
    process::Command,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Embedded, Group, lockfile_of};

const APP: &str = "bruk";
const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

#[derive(Deserialize)]
struct App {
    name: String,
    version: String,
}

#[derive(Deserialize)]
struct Lockfile {
    package: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

// Keep the format, version and app identity at the top when reading the output in a terminal.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bom {
    #[serde(rename = "$schema")]
    schema: &'static str,
    bom_format: &'static str,
    spec_version: &'static str,
    version: u32,
    metadata: Value,
    components: Vec<Value>,
    dependencies: Vec<Value>,
}

pub(super) fn generate(
    repo: &Path,
    manifest: &Path,
    groups: &[Group],
    toolchain: &str,
    embedded: &[Embedded],
) -> Result<String, String> {
    // The release stamps nsh.json. The workspace libraries and nsh runner stay at 0.0.0.
    let app: App =
        serde_json::from_slice(&fs::read(repo.join("nsh.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let lock = lockfile_of(manifest).ok_or("missing app Cargo.lock")?;
    let lock: Lockfile = toml::from_str(&fs::read_to_string(lock).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let target = env::var("TARGET").expect("Cargo sets TARGET");
    let tree = cargo_tree(repo, manifest, &target)?;
    let mut refs = BTreeMap::new();
    let mut components = registry_crates(lock, groups, embedded, &mut refs)?;
    let mut graph = dependencies(&tree, &refs)?;
    if graph.len() != components.len() + 1 {
        return Err("cargo tree and the license list disagree on the app's crates".to_owned());
    }
    let app_deps = graph.get_mut(APP).ok_or("missing app in cargo tree")?;
    let rust = toolchain
        .split_whitespace()
        .nth(1)
        .ok_or("missing rustc version")?;
    components.push(json!({
        "type": "library", "name": "Rust standard library", "version": rust,
        "bom-ref": "rust-std", "licenses": [{"expression": "Apache-2.0 OR MIT"}],
    }));
    app_deps.insert("rust-std");
    for (id, family) in [
        ("atkinson-next", "Atkinson Hyperlegible Next"),
        ("atkinson-mono", "Atkinson Hyperlegible Mono"),
    ] {
        components.push(json!({
            "type": "file", "name": family, "bom-ref": id,
            "licenses": [{"license": {"id": "OFL-1.1"}}],
        }));
        app_deps.insert(id);
    }
    let edges: Vec<_> = graph
        .into_iter()
        .map(|(id, deps)| json!({"ref": id, "dependsOn": deps}))
        .collect();
    let bom = Bom {
        schema: "https://cyclonedx.org/schema/bom-1.6.schema.json",
        bom_format: "CycloneDX",
        spec_version: "1.6",
        version: 1,
        metadata: json!({
            "component": {"type": "application", "bom-ref": APP, "name": app.name, "version": app.version},
            "lifecycles": [{"phase": "build"}],
            "properties": [
                {"name": "bruk:target", "value": target},
                {"name": "bruk:toolchain", "value": toolchain},
            ],
        }),
        components,
        dependencies: edges,
    };
    let mut json = serde_json::to_string_pretty(&bom).map_err(|e| e.to_string())?;
    json.push('\n');
    Ok(json)
}

/// Match cargo-about's feature and dependency selection. A workspace-wide metadata
/// resolution also enables features pulled in by the other platform runners.
fn cargo_tree(repo: &Path, manifest: &Path, target: &str) -> Result<String, String> {
    let output = Command::new(env::var_os("CARGO").expect("Cargo sets CARGO"))
        .current_dir(repo)
        .args([
            "tree",
            "--frozen",
            "--all-features",
            "--edges",
            "normal,build",
            "--prefix",
            "depth",
            "--format",
            "|{p}",
            "--color",
            "never",
            "--target",
            target,
            "--manifest-path",
        ])
        .arg(manifest)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "cargo tree failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| e.to_string())
}

/// Index Cargo's names and versions for the tree. Only include licensed packages from
/// the lockfile, which also lists unrelated platforms and dev dependencies.
fn registry_crates(
    lock: Lockfile,
    groups: &[Group],
    embedded: &[Embedded],
    refs: &mut BTreeMap<String, String>,
) -> Result<Vec<Value>, String> {
    let mut licenses = BTreeMap::new();
    for group in groups {
        for package in group.crates() {
            licenses
                .entry(package)
                .or_insert_with(BTreeSet::new)
                .insert(&group.id);
        }
    }
    let mut components = Vec::new();
    for package in lock.package {
        let Package {
            name,
            version,
            source,
            checksum,
        } = package;
        let key = format!("{name} v{version}");
        let Some(source) = source else {
            // Bruk's private crates and the runner together make up the application.
            refs.insert(key, APP.to_owned());
            continue;
        };
        let Some(ids) = licenses.remove(&(name.clone(), version.clone())) else {
            continue;
        };
        if source != CRATES_IO {
            return Err(format!("unsupported package source for {key}"));
        }
        let checksum = checksum.ok_or_else(|| format!("missing checksum for {key}"))?;
        let purl = format!("pkg:cargo/{name}@{}", version.replace('+', "%2B"));
        let licenses: Vec<_> = ids
            .iter()
            .map(|id| json!({"license": {"id": id}}))
            .collect();
        let mut component = json!({
            "type": "library", "name": name, "version": version,
            "bom-ref": purl, "purl": purl, "licenses": licenses,
            "hashes": [{"alg": "SHA-256", "content": checksum}],
        });
        if let Some(works) = embedded
            .iter()
            .find(|e| e.by.0 == name && e.by.1 == version)
        {
            component["components"] = json!([{"type": "data", "name": works.title}]);
        }
        components.push(component);
        refs.insert(key, purl);
    }
    if let Some(((name, version), _)) = licenses.first_key_value() {
        return Err(format!("{name} {version} is missing from the app lockfile"));
    }
    Ok(components)
}

/// `--prefix depth --format '|{p}'` gives `2|serde v1.0.230 (*)`. Record even repeated edges,
/// ignoring suffixes such as paths and deduplication markers. Fold edges within Bruk into APP.
fn dependencies<'a>(
    tree: &str,
    refs: &'a BTreeMap<String, String>,
) -> Result<BTreeMap<&'a str, BTreeSet<&'a str>>, String> {
    let mut graph = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut parents = Vec::new();
    for line in tree.lines() {
        let invalid = || format!("unexpected cargo tree entry: {line}");
        let (depth, rest) = line.split_once('|').ok_or_else(invalid)?;
        let depth: usize = depth.parse().map_err(|_| invalid())?;
        let mut words = rest.split_whitespace();
        let key = format!(
            "{} {}",
            words.next().ok_or_else(invalid)?,
            words.next().ok_or_else(invalid)?
        );
        let id = refs
            .get(&key)
            .ok_or_else(|| format!("{key} isn't in the license inventory"))?
            .as_str();
        if depth > parents.len() || (depth == 0 && id != APP) {
            return Err(invalid());
        }
        parents.truncate(depth);
        if let Some(&parent) = parents.last()
            && parent != id
        {
            graph.entry(parent).or_default().insert(id);
        }
        graph.entry(id).or_default();
        parents.push(id);
    }
    Ok(graph)
}
