//! Save a JSON document from a window or menu, even if it closes during the export.
use std::{fs::File, io, path::Path};

use nsh_core::{
    file_dialog::{FileFilter, SaveDialog},
    prelude::*,
};

use crate::jobs::{flatten_worker_result, run_in_background};

/// The writer runs off the UI thread. Cancelling the dialog leaves the caller's view alone.
pub fn export_json_file(
    title: &str,
    name: String,
    write: impl FnOnce(&mut File) -> io::Result<()> + Send + 'static,
    report: impl FnOnce(Result<(), String>) + 'static,
) {
    let answer = pick_save_path(
        SaveDialog::new()
            .title(title)
            .file_name(name)
            .filter(FileFilter::new("JSON", ["json"]))
            .button_label("Export"),
    );
    Owner::detached().run(|| {
        spawn(async move {
            let path = match answer.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(err) => return report(Err(format!("Cannot choose an export file. {err}"))),
            };
            run_in_background(
                "exporting JSON",
                move || write_export(&path, write),
                move |result| report(flatten_worker_result(result)),
            );
        })
    });
}

fn write_export(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        return Err(io::Error::other("Choose a .json file"));
    }
    // Replace the chosen file atomically, without following a link or exposing a partial file.
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    write(file.as_file_mut())?;
    file.persist(path)?;
    Ok(())
}
