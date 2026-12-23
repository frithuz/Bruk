//! Selecting an installation source belongs to the profile that opened the dialog.
//! Reading the selected package and committing a change happen on a worker.
use std::path::PathBuf;

use factory_modules::HostState;
use nsh_core::prelude::*;

use crate::{
    host::{is_current_host, module_host_slot},
    module_pages::{install_module_package, package_picker_error},
};

/// The file in an unpacked module's folder that stands for the folder in the dialog.
const MANIFEST: &str = "module.json";

/// The system's dialog picks files or folders, not both, so an unpacked module is picked by the
/// manifest in its folder.
fn package_dialog(replace: Option<&str>) -> FileDialog {
    let (title, button) = match replace {
        Some(id) => (
            format!("Replace {id} with a ZIP archive or a folder's {MANIFEST}"),
            "Replace",
        ),
        None => (
            format!("Choose a module's ZIP archive or the {MANIFEST} in its folder"),
            "Install",
        ),
    };
    file_dialog()
        .filter(FileFilter::new("Modules", ["zip", "json"]))
        .title(title)
        .button_label(button)
}

/// What to install for the file picked: the folder around a manifest, or else the archive.
fn package_source(picked: PathBuf) -> Result<PathBuf, String> {
    if picked.file_name().is_some_and(|name| name == MANIFEST) {
        return Ok(picked.parent().map(PathBuf::from).unwrap_or(picked));
    }
    if picked
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        return Err(format!("Choose a ZIP archive or a file named {MANIFEST}."));
    }
    Ok(picked)
}

/// Open a single local ZIP, or the folder of the manifest picked. Replacement is scoped to the
/// selected module ID.
pub fn choose_module_package(replace: Option<String>) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    if crate::reset::resetting_now() {
        return;
    }
    let answer = package_dialog(replace.as_deref()).open_file();
    Owner::detached().run(|| {
        spawn(async move {
            let picked = answer.await;
            if !is_current_host(&host) {
                return;
            }
            match picked {
                Ok(Some(path)) => match package_source(path) {
                    Ok(source) => install_module_package(source, replace),
                    Err(reason) => package_picker_error(reason),
                },
                Ok(None) => {}
                Err(reason) => package_picker_error(format!("Couldn’t choose a module. {reason}")),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_and_replacements_take_a_zip_or_a_manifest() {
        for id in [None, Some("acme.notes")] {
            let dialog = package_dialog(id);
            assert_eq!(
                dialog.filters,
                [FileFilter::new("Modules", ["zip", "json"])]
            );
            if let Some(id) = id {
                assert!(dialog.title.unwrap().contains(id));
                assert_eq!(dialog.button_label.as_deref(), Some("Replace"));
            }
        }
    }

    #[test]
    fn a_manifest_stands_for_its_folder_and_other_json_is_refused() {
        let source = |path: &str| package_source(PathBuf::from(path));
        assert_eq!(
            source("/a/acme.notes/module.json"),
            Ok(PathBuf::from("/a/acme.notes"))
        );
        assert_eq!(
            source("/a/acme.notes.zip"),
            Ok(PathBuf::from("/a/acme.notes.zip"))
        );
        assert!(source("/a/acme.notes/package.json").is_err());
    }
}
