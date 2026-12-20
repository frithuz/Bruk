//! One build inventory, exported as CycloneDX and SPDX. cargo-about selects the third-party
//! packages and licenses. Cargo supplies their edges and the SHA-256 of each registry archive.
//! Never publish Cargo's path-qualified package IDs, which include the builder's home directory.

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

struct Inventory<'a> {
    app: App,
    target: &'a str,
    toolchain: &'a str,
    components: Vec<Component>,
    graph: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

struct Component {
    id: String,
    name: String,
    version: Option<String>,
    kind: &'static str,
    licenses: Licenses,
    // Registry crates use their purl as the ID and have an archive checksum.
    checksum: Option<String>,
    embedded: Option<&'static str>,
}

enum Licenses {
    Ids(Vec<String>),
    Expression(&'static str),
}

pub(super) struct Documents {
    pub cyclonedx: String,
    pub spdx: String,
}

pub(super) fn generate(
    repo: &Path,
    manifest: &Path,
    target: &str,
    groups: &[Group],
    toolchain: &str,
    embedded: &[Embedded],
) -> Result<Documents, String> {
    // The release stamps nsh.json. The workspace libraries and nsh runner stay at 0.0.0.
    let app: App =
        serde_json::from_slice(&fs::read(repo.join("nsh.json")).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let lock = lockfile_of(manifest).ok_or("missing app Cargo.lock")?;
    let lock: Lockfile = toml::from_str(&fs::read_to_string(lock).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let tree = cargo_tree(repo, manifest, target)?;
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
    components.push(Component {
        id: "rust-std".to_owned(),
        name: "Rust standard library".to_owned(),
        version: Some(rust.to_owned()),
        kind: "library",
        licenses: Licenses::Expression("Apache-2.0 OR MIT"),
        checksum: None,
        embedded: None,
    });
    app_deps.insert("rust-std");
    for (id, family) in [
        ("atkinson-next", "Atkinson Hyperlegible Next"),
        ("atkinson-mono", "Atkinson Hyperlegible Mono"),
    ] {
        components.push(Component {
            id: id.to_owned(),
            name: family.to_owned(),
            version: None,
            kind: "file",
            licenses: Licenses::Ids(vec!["OFL-1.1".to_owned()]),
            checksum: None,
            embedded: None,
        });
        app_deps.insert(id);
    }

    let inventory = Inventory {
        app,
        target,
        toolchain,
        components,
        graph,
    };
    Ok(Documents {
        cyclonedx: pretty(&cyclonedx(&inventory))?,
        spdx: pretty(&spdx(&inventory))?,
    })
}

fn pretty(document: &impl Serialize) -> Result<String, String> {
    let mut json = serde_json::to_string_pretty(document).map_err(|e| e.to_string())?;
    json.push('\n');
    Ok(json)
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

fn cyclonedx(inventory: &Inventory<'_>) -> Bom {
    let mut components = Vec::new();
    for item in &inventory.components {
        let licenses = match &item.licenses {
            Licenses::Ids(ids) => ids
                .iter()
                .map(|id| json!({"license": {"id": id}}))
                .collect(),
            Licenses::Expression(expression) => vec![json!({"expression": expression})],
        };
        let mut component = json!({
            "type": item.kind, "name": item.name, "bom-ref": item.id, "licenses": licenses,
        });
        if let Some(version) = &item.version {
            component["version"] = json!(version);
        }
        if let Some(checksum) = &item.checksum {
            component["purl"] = json!(item.id);
            component["hashes"] = json!([{"alg": "SHA-256", "content": checksum}]);
        }
        if let Some(title) = item.embedded {
            component["components"] = json!([{"type": "data", "name": title}]);
        }
        components.push(component);
    }
    let app = &inventory.app;
    Bom {
        schema: "https://cyclonedx.org/schema/bom-1.6.schema.json",
        bom_format: "CycloneDX",
        spec_version: "1.6",
        version: 1,
        metadata: json!({
            "component": {"type": "application", "bom-ref": APP, "name": app.name, "version": app.version},
            "lifecycles": [{"phase": "build"}],
            "properties": [
                {"name": "bruk:target", "value": inventory.target},
                {"name": "bruk:toolchain", "value": inventory.toolchain},
            ],
        }),
        components,
        dependencies: inventory
            .graph
            .iter()
            .map(|(id, deps)| json!({"ref": id, "dependsOn": deps}))
            .collect(),
    }
}

fn spdx(inventory: &Inventory<'_>) -> Value {
    let app = &inventory.app;
    let root = "SPDXRef-bruk";
    let mut packages = vec![json!({
        "SPDXID": root, "name": app.name, "versionInfo": app.version,
        "primaryPackagePurpose": "APPLICATION", "filesAnalyzed": false,
        "downloadLocation": "NOASSERTION",
    })];
    let mut relationships = Vec::new();
    // Purls contain characters forbidden in SPDX IDs. Number the packages in inventory
    // order so versions and crates with similar names always have distinct IDs.
    let mut ids = BTreeMap::from([(APP, root.to_owned())]);
    for (index, item) in inventory.components.iter().enumerate() {
        let id = format!("SPDXRef-Package-{}", index + 1);
        // cargo-about has already selected among alternatives. Multiple remaining
        // licenses apply together, e.g. a crate and code it builds in.
        let license = match &item.licenses {
            Licenses::Ids(ids) => ids.join(" AND "),
            Licenses::Expression(expression) => (*expression).to_owned(),
        };
        let mut package = json!({
            "SPDXID": id, "name": item.name, "primaryPackagePurpose": item.kind.to_ascii_uppercase(),
            "downloadLocation": "NOASSERTION", "filesAnalyzed": false,
            "licenseConcluded": license,
        });
        if let Some(version) = &item.version {
            package["versionInfo"] = json!(version);
        }
        if let Some(checksum) = &item.checksum {
            package["checksums"] = json!([{"algorithm": "SHA256", "checksumValue": checksum}]);
            package["externalRefs"] = json!([{
                "referenceCategory": "PACKAGE-MANAGER", "referenceType": "purl",
                "referenceLocator": item.id,
            }]);
        }
        packages.push(package);
        if let Some(title) = item.embedded {
            let data = format!("{id}-data");
            packages.push(json!({
                "SPDXID": data, "name": title, "primaryPackagePurpose": "OTHER",
                "downloadLocation": "NOASSERTION", "filesAnalyzed": false,
            }));
            relationships.push(json!({
                "spdxElementId": id, "relationshipType": "CONTAINS", "relatedSpdxElement": data,
            }));
        }
        ids.insert(&item.id, id);
    }
    for (parent, children) in &inventory.graph {
        for child in children {
            relationships.push(json!({
                "spdxElementId": ids[parent], "relationshipType": "DEPENDS_ON",
                "relatedSpdxElement": ids[child],
            }));
        }
    }
    json!({
        "spdxVersion": "SPDX-2.3",
        "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT",
        "name": format!("{} {}", app.name, app.version),
        "documentNamespace": format!("urn:uuid:{}", uuid::Uuid::new_v4()),
        "creationInfo": {
            "created": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "creators": [format!("Tool: Bruk-{}", app.version)],
            "comment": format!("Build target {} with {}", inventory.target, inventory.toolchain),
        },
        "documentDescribes": [root],
        "packages": packages,
        "relationships": relationships,
    })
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
) -> Result<Vec<Component>, String> {
    let mut licenses = BTreeMap::new();
    for group in groups {
        for package in group.crates() {
            licenses
                .entry(package)
                .or_insert_with(BTreeSet::new)
                .insert(group.id.clone());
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
        components.push(Component {
            id: purl.clone(),
            embedded: embedded
                .iter()
                .find(|e| e.by.0 == name && e.by.1 == version)
                .map(|works| works.title),
            kind: "library",
            name,
            version: Some(version),
            licenses: Licenses::Ids(ids.into_iter().collect()),
            checksum: Some(checksum),
        });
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
