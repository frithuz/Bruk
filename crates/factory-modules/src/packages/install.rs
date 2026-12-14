//! Local package transactions. Only a complete, validated tree ever enters discovery.
//! Stage beside external/ so the final rename stays on the same filesystem.

use std::{fs, io, path::Path};

use factory_module_api::{CancelToken, ModuleId};
use serde::Deserialize;

use super::{
    AccessError, EXTERNAL_DIR, Package, PackageFailure, check_directory, check_root,
    copy::copy_package, inspect, installed, read_package_file,
};
use crate::{BUILTIN_MODULE_IDS, ModuleHost, lock};

impl ModuleHost {
    /// Copy a directory or ZIP into this profile. A new installation always needs review.
    /// Run on a worker thread. Cancellation is honored until the commit begins.
    pub fn install_package(&self, source: &Path, cancel: &CancelToken) -> Result<Package, String> {
        self.stage_package(None, source, cancel)
    }

    /// Replace the explicitly selected ID. Keep approval, the on/off choice, settings and
    /// storage. The launch check still requires review if the new request is broader.
    pub fn replace_package(
        &self,
        expected: &ModuleId,
        source: &Path,
        cancel: &CancelToken,
    ) -> Result<Package, String> {
        self.stage_package(Some(expected), source, cancel)
    }

    fn stage_package(
        &self,
        expected: Option<&ModuleId>,
        source: &Path,
        cancel: &CancelToken,
    ) -> Result<Package, String> {
        self.check_package_change(expected)?;
        let modules = &self.shared.modules_dir;
        fs::create_dir_all(modules).map_err(io_error)?;
        check_directory(modules).map_err(io_error)?;
        let work = tempfile::tempdir_in(modules).map_err(io_error)?;
        let incoming = work.path().join(".incoming");
        fs::create_dir(&incoming).map_err(io_error)?;
        copy_package(source, &incoming, cancel)?;

        // The picker may return a directory with any name. Validate the copy under
        // the exact name it would have in discovery, using the same inspector.
        let id = package_id(&incoming)?;
        if let Some(expected) = expected
            && expected != &id
        {
            return Err(format!("Cannot replace `{expected}` with `{id}`."));
        }
        let staged = work.path().join(id.as_str());
        fs::rename(incoming, &staged).map_err(io_error)?;
        let mut package = inspect(&staged).map_err(|err| err.reason)?;

        // Staging needn't block other switches. Recheck the live installation and
        // the host under the same lock used by approval and enablement.
        let _changes = lock(&self.registry.changes);
        self.check_package_change(Some(&id))?;
        check_directory(modules).map_err(io_error)?;
        let root = modules.join(EXTERNAL_DIR);
        if expected.is_none() {
            fs::create_dir_all(&root).map_err(io_error)?;
        }
        check_root(modules).map_err(io_error)?;
        let target = root.canonicalize().map_err(io_error)?.join(id.as_str());
        if expected.is_some() {
            if package_id(&target)? != id
                || target.canonicalize().map_err(io_error)?.file_name() != target.file_name()
            {
                return Err(format!("The selected installation does not match `{id}`."));
            }
        } else if !missing(&target)? {
            return Err(format!(
                "An installation already exists at {}.",
                target.display()
            ));
        }

        // Prepare the result before committing. No fallible lookup after the swap.
        let relative = package
            .executable
            .strip_prefix(&package.directory)
            .map_err(|err| err.to_string())?;
        package.executable = target.join(relative);
        package.directory = target;
        if cancel.is_cancelled() {
            return Err("Module installation cancelled".into());
        }
        self.withdraw_native(&id)?;
        let _guard = lock(&self.toggling);
        self.check_package_change(Some(&id))?;
        if expected.is_none() {
            // A manual deletion may not have been observed by a rescan yet.
            self.forget_approval(&id)?;
        }
        switch(&staged, &package.directory, expected.is_some()).map_err(io_error)?;
        Ok(package)
    }

    /// Remove this installation, its approval and on/off choice. Retain module settings,
    /// data, cache and credentials. No module code runs for removal.
    pub fn uninstall_package(&self, id: &ModuleId) -> Result<(), String> {
        let _changes = lock(&self.registry.changes);
        self.check_package_change(Some(id))?;
        let package = installed(&self.shared.modules_dir, id).map_err(|err| err.to_string())?;
        self.withdraw_native(id)?;
        let _guard = lock(&self.toggling);
        self.remove_package_path(&package.directory, Some(id))
    }

    /// Remove only the failed entry selected in this profile. Never follow a link or
    /// trust a broken manifest to identify whose approval should be removed.
    pub fn uninstall_invalid_package(&self, failure: &PackageFailure) -> Result<(), String> {
        let _changes = lock(&self.registry.changes);
        let modules = &self.shared.modules_dir;
        check_root(modules).map_err(io_error)?;
        let root = modules.join(EXTERNAL_DIR);
        // Use the name as returned by the filesystem, even on case-insensitive volumes.
        let current = self
            .discover_packages()
            .failures
            .into_iter()
            .find(|current| current.path.parent() == Some(root.as_path()) && current == failure)
            .ok_or("This failed installation changed. Scan for modules again.")?;
        let id = current
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| *name != EXTERNAL_DIR && !BUILTIN_MODULE_IDS.contains(name))
            .and_then(|name| ModuleId::new(name).ok());
        self.check_package_change(id.as_ref())?;
        if let Some(id) = id.as_ref() {
            self.withdraw_native(id)?;
        }
        let _guard = lock(&self.toggling);
        self.remove_package_path(&current.path, id.as_ref())
    }

    /// Call during a rescan for a previously known ID. An invalid or inaccessible
    /// installation is not evidence of removal. Returns true only for a missing entry.
    pub fn forget_missing_package(&self, id: &ModuleId) -> Result<bool, String> {
        let _guard = lock(&self.toggling);
        self.check_package_change(Some(id))?;
        let modules = &self.shared.modules_dir;
        match check_root(modules) {
            Ok(()) => {
                if !missing(&modules.join(EXTERNAL_DIR).join(id.as_str()))? {
                    return Ok(false);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_error(err)),
        }
        self.forget_approval(id)?;
        Ok(true)
    }

    fn check_package_change(&self, id: Option<&ModuleId>) -> Result<(), String> {
        if self.is_shut_down() {
            return Err(AccessError::ShutDown.to_string());
        }
        if let Some(id) = id
            && (id.as_str() == EXTERNAL_DIR
                || BUILTIN_MODULE_IDS.contains(&id.as_str())
                || self.modules.iter().any(|entry| &entry.manifest.id == id))
        {
            return Err(format!("The module ID `{id}` is reserved or in use."));
        }
        Ok(())
    }

    fn forget_approval(&self, id: &ModuleId) -> Result<(), String> {
        self.forget_exporter_grant(id)
            .map_err(|err| AccessError::Storage(err).to_string())?;
        self.shared
            .settings
            .save_external_state(id, None)
            .map_err(|err| AccessError::Storage(err).to_string())
    }

    // Take the entry out of discovery before clearing approval. Restore it intact
    // if the database write fails. The temporary directory owns only this entry.
    fn remove_package_path(&self, path: &Path, id: Option<&ModuleId>) -> Result<(), String> {
        let work = tempfile::tempdir_in(&self.shared.modules_dir).map_err(io_error)?;
        let saved = work.path().join("removed");
        switch(path, &saved, false).map_err(io_error)?;
        if let Some(id) = id
            && let Err(err) = self.forget_approval(id)
        {
            if let Err(restore) = switch(&saved, path, false) {
                let _ = work.keep();
                return Err(format!(
                    "{err} Could not restore the package ({restore}). Recover it from {}.",
                    saved.display()
                ));
            }
            return Err(err);
        }
        work.close().map_err(|err| {
            format!(
                "Uninstalled the package but could not delete {}: {err}",
                saved.display()
            )
        })
    }
}

// Read just the identity so an explicit same-ID update can repair an incompatible
// or damaged installation. A directory without a verifiable ID is never replaced.
fn package_id(directory: &Path) -> Result<ModuleId, String> {
    #[derive(Deserialize)]
    struct File {
        manifest: Identity,
    }
    #[derive(Deserialize)]
    struct Identity {
        id: ModuleId,
    }
    Ok(read_package_file::<File>(directory)?.manifest.id)
}

fn missing(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(io_error(err)),
    }
}

fn io_error(err: io::Error) -> String {
    format!("Cannot change the installed package: {err}")
}

// Exchange leaves the previous tree in the staging directory for cleanup. On
// failure the kernel leaves both trees where they were. Even a first install
// must not overwrite an entry placed by hand during validation.
#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn switch(source: &Path, target: &Path, replace: bool) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    let flags = if replace {
        RenameFlags::EXCHANGE
    } else {
        RenameFlags::NOREPLACE
    };
    Ok(renameat_with(CWD, source, CWD, target, flags)?)
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
fn switch(_source: &Path, _target: &Path, _replace: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "This platform cannot switch package directories atomically.",
    ))
}
