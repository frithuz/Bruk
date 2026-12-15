//! Only a marked, exclusively held disposable session with no work may be reclaimed.
//! A surviving worker, clone, chat or pending attachment is reason to leave the whole folder.

use std::{fs, io, path::Path};

use factory_config::profile::{LOCK_FILE, Launch, MARKER_FILE, Profile};

pub(crate) fn sweep(launch: &Launch) {
    let Some(profile) = launch.profile() else {
        return;
    };
    let Some(base) = profile.home().root().parent().and_then(Path::parent) else {
        return;
    };
    let sessions = base.join("Sessions");
    if sessions.is_symlink() {
        return;
    }
    let Ok(entries) = fs::read_dir(&sessions) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.path() == profile.home().root() {
            continue;
        }
        if let Some(id) = entry.file_name().to_str()
            && let Ok(stale) = Profile::existing_session(base, id)
        {
            discard_if_empty(&stale);
        }
    }
}

fn disposable(root: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some(
                LOCK_FILE | MARKER_FILE | "bruk.db" | "bruk.db-shm" | "bruk.db-wal"
                | "bruk.db-journal",
            ) if kind.is_file() => {}
            Some("projects" | "runs" | "chats" | "artifacts" | ".pasted") if kind.is_dir() => {
                if fs::read_dir(entry.path())?.next().is_some() {
                    return Ok(false);
                }
            }
            // Modules' installed tools and the shell's own storage belong to this session.
            Some("modules" | ".nsh") if kind.is_dir() => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

pub(crate) fn discard_if_empty(profile: &Profile) {
    let root = profile.home().root();
    if !profile.is_fresh() || profile.validate().is_err() || !disposable(root).unwrap_or(false) {
        return;
    }
    if !factory_storage::ProjectDatabase::session_is_empty(profile) {
        return;
    }
    // Rename while holding the stable lock. A concurrent sweep cannot open a new lock
    // under the old name halfway through removing the folder.
    let retired = root.with_file_name(format!(".removing-{}", profile.name().unwrap()));
    if matches!(retired.try_exists(), Ok(false))
        && fs::rename(root, &retired).is_ok()
        && let Err(err) = fs::remove_dir_all(&retired)
    {
        log::warn!(target: "bruk::storage", "session.cleanup_failed kind={:?}", err.kind());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_storage::ProjectDatabase;

    #[test]
    fn sweeping_requires_a_marked_unoccupied_session_without_work() {
        let temp = tempfile::tempdir().unwrap();
        let create = |name| Launch::isolated_dev(temp.path(), name).unwrap();
        let path = |l: &Launch| l.profile().unwrap().home().root().to_owned();
        let named = create(Some("User work"));
        let retained = path(&named);
        drop(named);
        let live = create(None);
        let active = create(None);
        let stale = create(None);
        let empty = path(&stale);
        ProjectDatabase::open_profile(stale.profile().unwrap()).unwrap();
        drop(stale);
        let work = create(None);
        let folder = path(&work);
        fs::create_dir_all(folder.join("runs/worker/worktree")).unwrap();
        drop(work);
        let pasted = create(None);
        let pending = path(&pasted).join(".pasted");
        fs::create_dir_all(&pending).unwrap();
        fs::write(pending.join("attachment"), "user work").unwrap();
        drop(pasted);
        let project = create(None);
        let db = ProjectDatabase::open_profile(project.profile().unwrap()).unwrap();
        db.register_project("test", temp.path(), "main", "")
            .unwrap();
        let project_path = path(&project);
        drop((db, project));
        sweep(&active);
        assert!(!empty.exists());
        for dir in [
            retained,
            path(&live),
            path(&active),
            folder,
            project_path,
            pending,
        ] {
            assert!(dir.exists(), "lost {dir:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_directory_is_never_swept() {
        let temp = tempfile::tempdir().unwrap();
        let stale = Launch::isolated_dev(temp.path(), None).unwrap();
        let root = stale.profile().unwrap().home().root().to_owned();
        let outside = temp.path().join("elsewhere");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), "sentinel").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("runs")).unwrap();
        drop(stale);
        sweep(&Launch::isolated_dev(temp.path(), None).unwrap());
        assert!(root.exists());
        assert!(outside.join("kept").exists());
    }
}
