//! Read the external packages in one profile, including those nobody has approved or turned on.
//! Discovery never calls into the executable, opens its resources or creates storage.
//! Recheck an installation with [`installed`] before trusting a previously reviewed package.

use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use factory_module_api::{ModuleId, ModuleManifest};
use factory_module_protocol::{Hello, Offer};
use serde::Deserialize;

use crate::BUILTIN_MODULE_IDS;

mod access;
mod copy;
mod install;
mod manual;
#[cfg(test)]
mod tests;
mod themes;

pub use access::{AccessError, ExternalState, PackageReview};
pub use manual::manual_catalog;
pub use themes::parse_theme_config;

/// Under the active profile's `modules` directory, alongside per-module writable storage.
pub const EXTERNAL_DIR: &str = "external";

/// A hello response has to fit in one protocol frame. Also bound reads of a growing file.
pub const MAX_MANIFEST_BYTES: u64 = factory_module_protocol::MAX_FRAME as u64;

#[derive(Deserialize)]
struct PackageFile {
    entrypoint: String,
    #[serde(flatten)]
    hello: Hello,
}

/// A static declaration with a checked, absolute entry point. Does not imply approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub directory: PathBuf,
    pub executable: PathBuf,
    pub hello: Hello,
}

impl Package {
    pub fn id(&self) -> &ModuleId {
        &self.manifest().id
    }

    pub fn manifest(&self) -> &ModuleManifest {
        &self.hello.manifest
    }
}

/// A directory that could not be read or did not contain a usable package.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {reason}")]
pub struct PackageFailure {
    pub path: PathBuf,
    pub reason: String,
}

impl PackageFailure {
    fn new(path: &Path, reason: impl ToString) -> Self {
        Self {
            path: path.to_owned(),
            reason: reason.to_string(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Discovery {
    pub packages: Vec<Package>,
    pub failures: Vec<PackageFailure>,
}

/// Read exactly one directory level under `<modules_dir>/external`. Do not search projects,
/// definition packs, module storage or nested packages. A missing installation root is normal.
pub fn discover(modules_dir: &Path) -> Discovery {
    let mut result = Discovery::default();
    let root = modules_dir.join(EXTERNAL_DIR);
    let entries = match check_root(modules_dir).and_then(|()| fs::read_dir(&root)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return result,
        Err(err) => {
            result.failures.push(PackageFailure::new(&root, err));
            return result;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                result.failures.push(PackageFailure::new(&root, err));
                continue;
            }
        };
        // Ignore loose files such as .DS_Store. Report aliases without following them.
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        match inspect(&entry.path()) {
            Ok(package) => result.packages.push(package),
            Err(err) => result.failures.push(err),
        }
    }
    result.packages.sort_by(|a, b| a.id().cmp(b.id()));
    result.failures.sort_by(|a, b| a.path.cmp(&b.path));
    result
}

/// Read a fresh copy from this profile, including after manual replacement or removal.
pub fn installed(modules_dir: &Path, id: &ModuleId) -> Result<Package, PackageFailure> {
    let path = modules_dir.join(EXTERNAL_DIR).join(id.as_str());
    check_root(modules_dir).map_err(|err| PackageFailure::new(&path, err))?;
    inspect(&path)
}

fn check_root(modules_dir: &Path) -> io::Result<()> {
    factory_types::self_host::modules(modules_dir);
    check_directory(modules_dir)?;
    check_directory(&modules_dir.join(EXTERNAL_DIR))
}

fn check_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} must be a directory, not an alias or file",
            path.display()
        )))
    }
}

/// Validate one directory named after the module, for example a staged copy before installation.
/// For an installed package use [`installed`] to check both parent directories too.
pub fn inspect(directory: &Path) -> Result<Package, PackageFailure> {
    read_package(directory).map_err(|reason| PackageFailure::new(directory, reason))
}

fn read_package_file<T: serde::de::DeserializeOwned>(directory: &Path) -> Result<T, String> {
    check_directory(directory).map_err(|err| err.to_string())?;
    let path = directory.join("module.json");
    let file_error = |err| format!("Cannot read module.json: {err}");
    if !fs::symlink_metadata(&path).map_err(file_error)?.is_file() {
        return Err("module.json must be a regular file inside the package".into());
    }
    let mut bytes = Vec::new();
    copy::open_regular(&path)
        .map_err(file_error)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("module.json exceeds the 8 MiB protocol frame limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|err| format!("Invalid module.json: {err}"))
}

// The package declaration can be checked before there is an executable on disk.
fn check_metadata(hello: &Hello, entrypoint: &str) -> Result<(), String> {
    let manifest = &hello.manifest;
    let id = manifest.id.as_str();
    if id == EXTERNAL_DIR || BUILTIN_MODULE_IDS.contains(&id) {
        return Err(format!("Bruk reserves the module ID `{id}`"));
    }
    if manifest.version.contains(char::is_control) || manifest.name.contains(char::is_control) {
        return Err("The module name and version cannot contain control characters".into());
    }
    for features in [&hello.features, &hello.required_features] {
        let mut seen = BTreeSet::new();
        if features
            .iter()
            .any(|f| f.trim().is_empty() || !seen.insert(f))
        {
            return Err("Feature names must be nonempty and unique within each list".into());
        }
    }
    Offer::default()
        .negotiate(hello)
        .map_err(|err| err.to_string())?;
    // Check the unnormalised components, including on platforms where backslashes are legal.
    if entrypoint.contains(['\\', ':', '\0'])
        || entrypoint
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err("The entrypoint must be a relative path inside the package".into());
    }
    Ok(())
}

fn read_package(directory: &Path) -> Result<Package, String> {
    let PackageFile { hello, entrypoint } = read_package_file(directory)?;
    check_metadata(&hello, &entrypoint)?;
    let manifest = &hello.manifest;
    let id = manifest.id.as_str();
    // Only the correctly named directory can claim this ID, regardless of scan order.
    if directory.file_name().and_then(|name| name.to_str()) != Some(id) {
        return Err(if directory.with_file_name(id).symlink_metadata().is_ok() {
            format!("Duplicate module ID `{id}`. Only the directory named `{id}` may use it.")
        } else {
            format!("The directory name must match the module ID `{id}`")
        });
    }
    manifest.validate().map_err(|err| err.to_string())?;
    let directory = directory.canonicalize().map_err(|err| err.to_string())?;
    // Opening a path by ID may have matched a differently spelled folder on macOS.
    if directory.file_name().and_then(|name| name.to_str()) != Some(id) {
        return Err("The installed directory name must match the module ID exactly".into());
    }
    let executable = executable_path(&directory, &entrypoint)?;
    check_resources(&directory).map_err(|e| format!("Invalid package contents: {e}"))?;
    Ok(Package {
        directory,
        executable,
        hello,
    })
}

fn executable_path(directory: &Path, entrypoint: &str) -> Result<PathBuf, String> {
    let mut path = directory.to_owned();
    let mut parts = entrypoint.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        if parts.peek().is_some() {
            check_directory(&path).map_err(|err| format!("Invalid entrypoint directory: {err}"))?;
        }
    }
    let metadata = fs::symlink_metadata(&path)
        .map_err(|err| format!("Cannot find entrypoint `{entrypoint}`: {err}"))?;
    if !metadata.is_file() {
        return Err("The entrypoint must be a regular file inside the package".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("The entrypoint `{entrypoint}` is not executable"));
        }
    }
    Ok(path)
}

// Apply the same restriction to resources as to the entry point. Walk the
// directory iteratively and cap work even on manually copied packages.
pub(super) const MAX_ENTRIES: usize = 20_000;

fn check_resources(root: &Path) -> io::Result<()> {
    let mut directories = vec![root.to_owned()];
    let mut count = 0;
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            count += 1;
            if count > MAX_ENTRIES {
                return Err(io::Error::other("Too many files in the package"));
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(entry.path());
            } else if !kind.is_file() {
                return Err(io::Error::other(
                    "Packages may contain only regular files and directories",
                ));
            }
        }
    }
    Ok(())
}
