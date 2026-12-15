//! Create a fresh private directory. Every file is created exclusively through
//! its pinned parent. Only a fully written, synced manifest gets a commit marker.
use super::{AtomicBool, Ordering, Preview, count, sha256};
use factory_workflow_runtime::artifact::Directory;
use std::{
    io::{self, Write},
    path::Path,
};

const VERIFY: &[u8] = include_bytes!("../../../../../examples/artifacts/verify-package.py");
const CANCELED: &str = "Export canceled.";
const FAILED: &str = "Cannot write the package. Check the folder and available space.";

fn problem(error: io::Error) -> &'static str {
    if error.kind() == io::ErrorKind::StorageFull {
        "Insufficient disk space. Choose a different folder."
    } else {
        FAILED
    }
}

fn write(dir: &Directory, name: &str, bytes: &[u8]) -> io::Result<()> {
    let mut file = dir.create(name)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .inspect_err(|_| {
            drop(file);
            let _ = dir.remove(name);
        })
}

impl Preview {
    pub(super) fn save(&self, folder: &Path, cancel: &AtomicBool) -> Result<String, &'static str> {
        self.write_package(folder, cancel, write)
    }

    fn write_package(
        &self,
        folder: &Path,
        cancel: &AtomicBool,
        write: impl Fn(&Directory, &str, &[u8]) -> io::Result<()>,
    ) -> Result<String, &'static str> {
        let check = || {
            if cancel.load(Ordering::Acquire) {
                Err(CANCELED)
            } else {
                Ok(())
            }
        };
        check()?;
        let parent = Directory::open(folder).map_err(problem)?;
        let name = format!("bruk-artifacts-{}", uuid::Uuid::new_v4());
        let dir = parent.create_private_dir(&name).map_err(problem)?;
        let path = folder.join(&name);
        let mut created = Vec::new();
        let mut save = |file: &str, bytes: &[u8]| {
            write(&dir, file, bytes).map_err(problem)?;
            created.push(file.to_owned());
            dir.verify_copy(file, bytes)
        };
        let result = (|| {
            parent.sync().map_err(problem)?;
            save("INCOMPLETE", b"Interrupted export. Discard this folder.\n")?;
            save("verify.py", VERIFY)?;
            let mut manifest = Vec::new();
            let mut included = 0;
            for item in &self.items {
                check()?;
                let mut record = item.record.clone();
                if let Some(bytes) = record.resolve(&item.choice.file, &self.secrets) {
                    let file = record.file.as_deref().ok_or(FAILED)?;
                    save(file, &bytes)?;
                    included += 1;
                }
                serde_json::to_writer(&mut manifest, &record).map_err(|_| FAILED)?;
                manifest.push(b'\n');
            }
            save("manifest.jsonl", &manifest)?;
            dir.sync().map_err(problem)?;
            check()?;
            if !dir.still_at(&path).map_err(problem)? {
                return Err(FAILED);
            }
            save("COMPLETE", format!("{}\n", sha256(&manifest)).as_bytes())?;
            check()?;
            dir.remove("INCOMPLETE").map_err(problem)?;
            dir.sync().map_err(problem)?;
            Ok(included)
        })();
        let included = result.inspect_err(|_| {
            // The picker may point into a shared folder. Never recursively
            // delete a replacement at the package's original path.
            for file in created.iter().rev() {
                let _ = dir.remove(file);
            }
            if dir.still_at(&path).unwrap_or(false) {
                let _ = parent.remove_empty_dir(&name);
            }
        })?;
        Ok(format!(
            "Saved {name} · {} · {} omitted",
            count(included, "file"),
            self.items.len() - included
        ))
    }
}

#[cfg(test)]
mod tests;
