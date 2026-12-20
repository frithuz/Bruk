//! Exercise the installed app's public commands. The build checks the underlying license texts.
use std::{io::Write, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};

use crate::probe::Probe;
use factory_bundle::process::cancelled;

const RUNNER: &str = "nsh-macos-app";
const FONTS: &str =
    "Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono\nSIL Open Font License 1.1\n";
const STANDARD: &str = "\nThe Rust Standard Library\nBuilt into Bruk by rustc ";
const EMBEDDED: &str = "\nSyntax definitions and themes\nEmbedded in two-face ";

// Derived struct deserializers also accept positional arrays. CycloneDX requires
// named fields, so only pass objects through to the typed field checks.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a CycloneDX object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(Fields(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bom {
    bom_format: String,
    spec_version: String,
    metadata: Object<Metadata>,
    components: Vec<Object<Component>>,
}

#[derive(Deserialize)]
struct Metadata {
    component: Object<Application>,
}

#[derive(Deserialize)]
struct Application {
    version: String,
}

#[derive(Deserialize)]
struct Component {
    name: String,
    version: Option<String>,
}

fn command(image: &Path, timeout: Duration, name: &str) -> Result<Vec<u8>> {
    // Each invocation gets a fresh home, including a new BRUK_HOME.
    let output = Probe::new(image, timeout)?.run(&[name])?;
    ensure!(
        output.success(),
        "{} {name} exited with {}: {}",
        image.display(),
        output
            .status
            .code()
            .map_or_else(|| output.status.to_string(), |n| n.to_string()),
        output.stderr_text()
    );
    Ok(output.stdout)
}

// Bruk wraps the comma-separated Used by lists, even between a crate and its version.
// Ignore appearances in unrelated license texts and similarly named crates.
fn listed<'a>(notices: &'a str, name: &str) -> Option<&'a str> {
    notices
        .split("\nUsed by ")
        .skip(1)
        .filter_map(|section| section.split_once("\n\n"))
        .flat_map(|(list, _)| list.split(','))
        .find_map(|item| {
            let mut words = item.split_whitespace();
            let krate = words.next()?;
            let version = words.next()?;
            (krate == name && version.starts_with(|c: char| c.is_ascii_digit())).then_some(version)
        })
}

fn check_notices(notices: &str) -> Result<&str> {
    ensure!(
        notices.contains(FONTS),
        "license doesn't print the Atkinson Hyperlegible fonts' license"
    );
    ensure!(
        !notices.contains("was made without the list of its Rust crates"),
        "built without the list of its crates and their licenses"
    );
    let runner = listed(notices, RUNNER).context("license doesn't list nsh-macos-app")?;
    ensure!(
        notices.contains(STANDARD)
            && !notices.contains("was made without the Rust standard library's notices"),
        "license doesn't print the Rust standard library's notices"
    );
    if listed(notices, "two-face").is_some() {
        ensure!(
            notices.contains(EMBEDDED),
            "license lists two-face but doesn't print the licenses of the syntax definitions and themes it embeds"
        );
    }
    Ok(runner)
}

fn check_sbom(bytes: &[u8], version: Option<&str>, runner: &str, notices: &str) -> Result<()> {
    let Object(bom): Object<Bom> =
        serde_json::from_slice(bytes).context("invalid CycloneDX JSON")?;
    ensure!(
        bom.bom_format == "CycloneDX" && bom.spec_version == "1.6",
        "expected a CycloneDX 1.6 document"
    );
    let Object(Metadata {
        component: Object(app),
    }) = bom.metadata;
    let app_version = app.version;
    ensure!(!app_version.trim().is_empty(), "missing SBOM app version");
    if let Some(version) = version {
        ensure!(
            app_version == version,
            "sbom doesn't identify release {version}"
        );
    }
    let mut runners = bom
        .components
        .iter()
        .filter(|Object(component)| component.name == RUNNER);
    let Object(component) = runners.next().context("sbom doesn't list nsh-macos-app")?;
    ensure!(
        component.version.as_deref() == Some(runner) && runners.next().is_none(),
        "SBOM and license notices disagree on the packaged runner"
    );
    if bom
        .components
        .iter()
        .any(|Object(component)| component.name == "two-face")
    {
        ensure!(
            listed(notices, "two-face").is_some(),
            "missing two-face notices"
        );
    }
    Ok(())
}

pub fn check(
    image: &Path,
    timeout: Duration,
    version: Option<&str>,
    destination: Option<&Path>,
) -> Result<()> {
    let notices = command(image, timeout, "license")?;
    let notices = std::str::from_utf8(&notices).context("invalid license text")?;
    let runner = check_notices(notices)?;
    let bytes = command(image, timeout, "sbom")?;
    check_sbom(&bytes, version, runner, notices)?;
    ensure!(!cancelled(), "cancelled");
    if let Some(path) = destination {
        // Publish the original bytes atomically, without reserializing or normalizing whitespace.
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().context("missing SBOM directory")?)?;
        file.write_all(&bytes)?;
        ensure!(!cancelled(), "cancelled");
        file.persist(path)?;
    }
    Ok(())
}
