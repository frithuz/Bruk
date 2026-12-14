//! Deleting what Bruk made, for a reset that leaves the machine as it was before Bruk's first
//! launch, without touching anyone's work.
//!
//! Only the paths Bruk itself makes are deleted, by name, never a whole Bruk folder: people keep
//! their clones in it, and can keep anything else there too. Links are deleted as links, so what
//! they lead to, such as a Codex login of the user's own, stays. Git worktrees of runs and chats
//! stay where they are, whatever state they're in: they can hold changes that are nowhere else.

use std::{
    ffi::OsString,
    fmt, fs, io,
    path::{Path, PathBuf},
};

use crate::bruk_home::{BrukHome, HomeEnvironment, display_with_tilde};

/// What SQLite adds to a database's file name for the files it keeps beside it.
const DATABASE_SIDE_FILES: [&str; 3] = ["-journal", "-wal", "-shm"];

/// Something a reset couldn't delete, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftBehind {
    pub path: PathBuf,
    pub reason: String,
}

impl LeftBehind {
    fn new(path: &Path, err: &io::Error) -> Self {
        log::warn!("reset.left_behind path={} err={err}", path.display());
        Self {
            path: path.to_path_buf(),
            reason: err.to_string(),
        }
    }
}

impl fmt::Display for LeftBehind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", display_with_tilde(&self.path), self.reason)
    }
}

impl BrukHome {
    /// Deletes what modules, runs and chats left in the folder: all of `modules/`, and all of
    /// `runs/` and `chats/` but the git worktrees in them. Goes on past what can't be deleted, and
    /// returns it.
    pub fn delete_working_files(&self) -> Vec<LeftBehind> {
        let mut left = Vec::new();
        delete(&self.root().join(".pasted"), &mut left);
        let modules = self.modules_dir();
        if is_folder(&modules) {
            // One by one, so one that can't be deleted doesn't keep the others.
            for module in entries_of(&modules, &mut left) {
                delete(&module, &mut left);
            }
            remove_if_empty(&modules, &mut left);
        } else {
            delete(&modules, &mut left);
        }
        for dir in [self.runs_dir(), self.chats_dir()] {
            if is_folder(&dir) {
                delete_all_but_worktrees(&dir, &mut left);
            } else if fs::symlink_metadata(&dir).is_ok() {
                // A link to a folder elsewhere: git knows the worktrees in it by this path.
                log::info!("reset.link_kept path={}", dir.display());
            }
        }
        left
    }

    /// Deletes the database's files, the database itself last: while it's there, Bruk opens this
    /// folder again and a reset can finish the job.
    pub fn delete_database(&self) -> Result<(), LeftBehind> {
        let side_files = DATABASE_SIDE_FILES.map(|suffix| {
            let mut path = OsString::from(self.database_path());
            path.push(suffix);
            PathBuf::from(path)
        });
        for path in side_files
            .iter()
            .map(PathBuf::as_path)
            .chain([self.database_path()])
        {
            match fs::remove_file(path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => {
                    return Err(LeftBehind::new(path, &err));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl HomeEnvironment {
    /// Deletes what Bruk keeps in the platform's cache folder: the updates it downloaded.
    pub fn delete_caches(&self) -> Vec<LeftBehind> {
        let mut left = Vec::new();
        delete(&self.cache_dir, &mut left);
        left
    }

    /// Forgets the folder remembered from first-launch setup. Does nothing while `BRUK_HOME` names
    /// the folder: the one remembered is then another Bruk's.
    pub fn forget_root(&self) -> Result<(), LeftBehind> {
        if self.env_override.is_some() {
            return Ok(());
        }
        match fs::remove_file(&self.locator_path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(LeftBehind::new(&self.locator_path, &err))
            }
            _ => Ok(()),
        }
    }
}

/// Whether `path` is a folder itself, not a link to one.
fn is_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

fn entries_of(dir: &Path, left: &mut Vec<LeftBehind>) -> Vec<PathBuf> {
    match fs::read_dir(dir).and_then(|entries| {
        entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<io::Result<Vec<_>>>()
    }) {
        Ok(entries) => entries,
        Err(err) => {
            left.push(LeftBehind::new(dir, &err));
            Vec::new()
        }
    }
}

/// Deletes `path`, whatever it is: a folder with all it holds, and a link without what it leads
/// to.
fn delete(path: &Path, left: &mut Vec<LeftBehind>) {
    let deleted = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path).or_else(|_| {
            // Packages can come with folders that nothing can be deleted from.
            make_folders_writable(path);
            fs::remove_dir_all(path)
        }),
        Ok(_) => fs::remove_file(path),
        Err(err) => Err(err),
    };
    if let Err(err) = deleted
        && err.kind() != io::ErrorKind::NotFound
    {
        left.push(LeftBehind::new(path, &err));
    }
}

/// Deletes everything in the folder `dir` but the git worktrees in it, however deep, with the
/// folders that lead to them, then `dir` itself if nothing stayed.
fn delete_all_but_worktrees(dir: &Path, left: &mut Vec<LeftBehind>) {
    make_writable(dir);
    for path in entries_of(dir, left) {
        if !is_folder(&path) {
            delete(&path, left);
        } else if fs::symlink_metadata(path.join(".git")).is_ok() {
            log::info!("reset.worktree_kept path={}", path.display());
        } else {
            delete_all_but_worktrees(&path, left);
        }
    }
    remove_if_empty(dir, left);
}

fn remove_if_empty(dir: &Path, left: &mut Vec<LeftBehind>) {
    if fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
        && let Err(err) = fs::remove_dir(dir)
    {
        left.push(LeftBehind::new(dir, &err));
    }
}

/// Lets the owner change what the folder `dir` and every folder in it hold. What it can't change
/// shows when it's deleted.
fn make_folders_writable(dir: &Path) {
    make_writable(dir);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_folder(&entry.path()) {
            make_folders_writable(&entry.path());
        }
    }
}

#[cfg(unix)]
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    const OWNER_ALL: u32 = 0o700;
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.permissions().mode() & OWNER_ALL != OWNER_ALL
    {
        let mode = meta.permissions().mode() | OWNER_ALL;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }
}

#[cfg(not(unix))]
fn make_writable(_dir: &Path) {}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        process::{Command, Stdio},
    };

    use tempfile::TempDir;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?} failed: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn put(path: PathBuf, content: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn repository(path: PathBuf) -> PathBuf {
        fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "--quiet", "-b", "main"]);
        git(&path, &["config", "user.name", "Test"]);
        git(&path, &["config", "user.email", "test@example.com"]);
        put(path.join("README.md"), "# api\n");
        git(&path, &["add", "."]);
        git(&path, &["commit", "--quiet", "-m", "init"]);
        path
    }

    fn worktree(repository: &Path, path: PathBuf, branch: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let to = path.to_str().unwrap();
        git(
            repository,
            &["worktree", "add", "--quiet", "-b", branch, to],
        );
        path
    }

    #[test]
    fn working_files_go_and_checkouts_worktrees_and_other_files_stay() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        let linked = repository(temp.path().join("code").join("api"));
        let cloned = repository(home.projects_dir().join("web"));
        let of_run = worktree(&linked, home.run_dir("run-1").join("worktree"), "run-1");
        let lane = worktree(&linked, home.run_dir("run-1").join("lane-0"), "lane-0");
        let of_chat = worktree(&cloned, home.chat_dir("chat-1").join("worktree"), "chat-1");
        put(of_run.join("README.md"), "# changed\n");
        put(of_run.join("new.txt"), "never committed");
        put(of_chat.join("note.txt"), "never committed");

        let bundle = put(home.run_dir("run-1").join("bundles/0/step.json"), "{}");
        let done_run = put(home.run_dir("run-2").join("bundles/0/step.json"), "{}");
        let attachment = put(home.chat_dir("chat-1").join("attachments/shot.png"), "png");
        let done_chat = put(home.chat_dir("chat-2").join("attachments/a.txt"), "a");
        let agent = put(home.modules_dir().join("bruk.claude/data/node/bin"), "node");
        let database = put(home.database_path().to_path_buf(), "db");
        let theirs = put(home.root().join("notes.txt"), "mine");

        assert_eq!(home.delete_working_files(), []);

        for gone in [bundle, done_run, attachment, done_chat, agent] {
            assert!(!gone.exists(), "{} is still there", gone.display());
        }
        assert!(!home.modules_dir().exists());
        assert!(!home.run_dir("run-2").exists());
        assert!(!home.chat_dir("chat-2").exists());
        assert_eq!(fs::read(&database).unwrap(), b"db");
        assert_eq!(fs::read(&theirs).unwrap(), b"mine");
        // Each worktree is as it was, and git still knows it.
        assert_eq!(
            git(&of_run, &["status", "--porcelain"]),
            "M README.md\n?? new.txt"
        );
        assert_eq!(git(&of_run, &["branch", "--show-current"]), "run-1");
        assert_eq!(git(&lane, &["status", "--porcelain"]), "");
        assert_eq!(git(&of_chat, &["status", "--porcelain"]), "?? note.txt");
        assert!(git(&linked, &["worktree", "list"]).contains("run-1"));
        assert_eq!(git(&cloned, &["status", "--porcelain"]), "");

        // Again, with nothing left to delete.
        assert_eq!(home.delete_working_files(), []);
        assert!(of_run.join("new.txt").exists());
    }

    #[test]
    fn links_go_and_what_they_lead_to_stays() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        let login = put(temp.path().join("codex").join("auth.json"), "token");
        let elsewhere = put(temp.path().join("shared").join("skill.md"), "skill");
        let codex_home = home.modules_dir().join("bruk.codex/data/codex-home");
        fs::create_dir_all(&codex_home).unwrap();
        symlink(&login, codex_home.join("auth.json")).unwrap();
        fs::create_dir_all(home.run_dir("run-1")).unwrap();
        symlink(
            elsewhere.parent().unwrap(),
            home.run_dir("run-1").join("skills"),
        )
        .unwrap();

        assert_eq!(home.delete_working_files(), []);

        assert!(!home.modules_dir().exists());
        assert!(!home.runs_dir().exists());
        assert_eq!(fs::read(&login).unwrap(), b"token");
        assert_eq!(fs::read(&elsewhere).unwrap(), b"skill");
    }

    #[test]
    fn a_modules_folder_thats_a_link_goes_and_runs_kept_elsewhere_stay() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        let other_disk = temp.path().join("disk");
        let module = put(other_disk.join("modules/bruk.claude/data/a"), "a");
        let run = put(other_disk.join("runs/run-1/worktree/.git"), "gitdir: x");
        fs::create_dir_all(home.root()).unwrap();
        symlink(other_disk.join("modules"), home.modules_dir()).unwrap();
        symlink(other_disk.join("runs"), home.runs_dir()).unwrap();

        assert_eq!(home.delete_working_files(), []);

        assert!(fs::symlink_metadata(home.modules_dir()).is_err());
        assert!(fs::symlink_metadata(home.runs_dir()).is_ok());
        assert!(module.exists() && run.exists());
    }

    #[test]
    fn folders_nothing_can_be_deleted_from_go_too() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        for file in [
            put(
                home.modules_dir().join("bruk.codex/data/store/pkg/a.js"),
                "a",
            ),
            put(home.run_dir("run-1").join("bundles/0/step.json"), "{}"),
        ] {
            fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o555)).unwrap();
        }

        assert_eq!(home.delete_working_files(), []);
        assert!(!home.modules_dir().exists());
        assert!(!home.runs_dir().exists());
    }

    #[test]
    fn what_cant_be_deleted_is_said_and_the_rest_goes() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        put(home.modules_dir().join("bruk.claude/data/a"), "a");
        put(home.run_dir("run-1").join("bundles/0/step.json"), "{}");
        // The folder the module's is in can't be changed, so its now empty folder can't go.
        fs::set_permissions(home.modules_dir(), fs::Permissions::from_mode(0o555)).unwrap();

        let left = home.delete_working_files();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].path, home.modules_dir().join("bruk.claude"));
        assert!(
            left[0].to_string().contains("modules/bruk.claude"),
            "{}",
            left[0]
        );
        assert!(!home.runs_dir().exists());

        // Once it can, the next reset finishes the job.
        fs::set_permissions(home.modules_dir(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(home.delete_working_files(), []);
        assert!(!home.modules_dir().exists());
    }

    #[test]
    fn the_database_goes_with_its_side_files_and_nothing_else() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path());
        for name in ["bruk.db", "bruk.db-journal", "bruk.db-wal", "bruk.db-shm"] {
            put(temp.path().join(name), "x");
        }
        let backup = put(temp.path().join("bruk.db.backup"), "theirs");

        home.delete_database().unwrap();
        home.delete_database().unwrap();

        let left: Vec<PathBuf> = fs::read_dir(temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left, [backup]);
    }

    #[test]
    fn the_remembered_folder_and_downloads_are_forgotten_unless_bruk_home_names_the_folder() {
        let temp = TempDir::new().unwrap();
        let mut environment = HomeEnvironment {
            env_override: Some(temp.path().join("dev")),
            default_root: temp.path().join("home/Bruk"),
            locator_path: temp.path().join("support/Bruk/location"),
            cache_dir: temp.path().join("caches/dev.frithuz.bruk"),
        };
        put(environment.locator_path.clone(), "/elsewhere/Bruk\n");
        put(environment.cache_dir.join("updates/download-1.tar.gz"), "x");
        let others = put(temp.path().join("caches/other.app/a"), "a");

        // The folder remembered is the one Bruk opens without `BRUK_HOME`.
        environment.forget_root().unwrap();
        assert!(environment.locator_path.exists());

        environment.env_override = None;
        environment.forget_root().unwrap();
        environment.forget_root().unwrap();
        assert!(!environment.locator_path.exists());

        assert_eq!(environment.delete_caches(), []);
        assert_eq!(environment.delete_caches(), []);
        assert!(!environment.cache_dir.exists());
        assert!(others.exists());
    }
}
