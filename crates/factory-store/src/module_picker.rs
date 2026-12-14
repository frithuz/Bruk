//! Selecting an installation source belongs to the profile that opened the dialog.
//! Reading the selected package and committing a change happen on a worker.
use factory_modules::HostState;
use nsh_core::{
    file_dialog::{FileFilter, OpenDialog},
    prelude::*,
};

use crate::{
    host::{is_current_host, module_host_slot},
    module_pages::{install_module_package, package_picker_error},
};

fn package_dialog(replace: Option<&str>) -> OpenDialog {
    let (title, button) = match replace {
        Some(id) => (
            format!("Replace {id} with a folder or ZIP archive"),
            "Replace",
        ),
        None => (
            "Choose a module folder or ZIP archive".to_owned(),
            "Install",
        ),
    };
    OpenDialog::files_and_folders()
        .filter(FileFilter::new("ZIP archives", ["zip"]))
        .title(title)
        .button_label(button)
}

/// Open a single local folder or ZIP. Replacement is scoped to the selected module ID.
pub fn choose_module_package(replace: Option<String>) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    if crate::reset::resetting_now() {
        return;
    }
    let answer = pick_paths(package_dialog(replace.as_deref()));
    Owner::detached().run(|| {
        spawn(async move {
            let picked = answer.await;
            if !is_current_host(&host) {
                return;
            }
            match picked {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        install_module_package(path, replace);
                    }
                }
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
    fn installs_and_replacements_take_a_single_folder_or_zip() {
        for id in [None, Some("acme.notes")] {
            let dialog = package_dialog(id);
            assert!(dialog.picks_files() && dialog.picks_folders());
            assert!(!dialog.multiple);
            assert_eq!(dialog.filters, [FileFilter::new("ZIP archives", ["zip"])]);
            if let Some(id) = id {
                assert!(dialog.title.unwrap().contains(id));
                assert_eq!(dialog.button_label.as_deref(), Some("Replace"));
            }
        }
    }
}
