//! Each repository's `.git/worktrees/`, changed one thing at a time (BRUK-190). Git adds an entry
//! there for each worktree it adds, deletes one as a worktree is removed or pruned, and reads them
//! all as it adds another worktree or deletes a branch, so two of those at once in one repository
//! can fail: one reads an entry the other is still writing or partway through deleting. Bruk does
//! them from many threads at once (read-only subagents' throwaway copies, runs' and chats'
//! worktrees, and their cleanup), so each goes through its repository's lock here, one table of
//! them for the whole process, whichever Bruk or host it's for.
//!
//! A lock is held only for the change itself, which is local and short, and every git call made
//! holding it is time-limited ([`locked_git`]): never through a checkout, a filter, a Git LFS
//! download or a hook, which can take as long as they like. So adding a worktree comes in three
//! steps ([`add_branch_worktree`]), and only the first holds the lock. Locks aren't re-entrant
//! and are never nested: a submodule has a lock of its own, and a copy of a repository takes its
//! submodules' locks one at a time after letting go of the repository's.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::Duration,
};

use factory_types::{ChildCommand, ChildError};

/// How long a local git call gets, and so how long one made holding a repository's worktree
/// lock can keep others waiting.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long `git worktree remove` gets, holding the lock: it deletes the whole working tree.
pub const GIT_WORKTREE_REMOVE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// The lock of each repository someone holds or waits for, by its canonical common git dir. An
/// entry goes once nobody holds or waits for its lock, so that the many repositories tests make
/// don't pile up.
static LOCKS: Mutex<BTreeMap<PathBuf, SharedLock>> = Mutex::new(BTreeMap::new());

/// A repository's lock in [`LOCKS`], and how many [`TableEntry`]s have it: everyone who holds or
/// waits for it.
struct SharedLock {
    mutex: Arc<Mutex<()>>,
    users: usize,
}

/// The folder git keeps for the repository `dir` is in, which all of its worktrees share
/// (`git rev-parse --git-common-dir`), made absolute and canonical: the key of the repository's
/// worktree lock. A linked worktree, the main checkout and any folder in them have the same one,
/// and a checked-out submodule one of its own.
pub fn git_common_dir(dir: &Path) -> Result<PathBuf, String> {
    let common = locked_git(dir, &["rev-parse", "--git-common-dir"], GIT_TIMEOUT)?;
    if common.is_empty() {
        return Err(format!(
            "git named no repository folder for {}",
            dir.display()
        ));
    }
    let path = dir.join(common);
    fs::canonicalize(&path).map_err(|err| format!("couldn't resolve {}: {err}", path.display()))
}

/// Runs `f` holding the worktree lock of the repository whose common git dir is `common_dir`
/// ([`git_common_dir`]), waiting for it as long as it takes: whoever holds it only makes
/// time-limited git calls. Not re-entrant: `f` mustn't take the same lock, nor drop anything
/// that removes a throwaway copy of the same repository.
pub fn with_worktree_lock<T>(common_dir: &Path, f: impl FnOnce() -> T) -> T {
    let entry = TableEntry::get(common_dir);
    let _held = entry.hold();
    f()
}

/// [`with_worktree_lock`] for the repository `dir` is in, or `f` without a lock when git can't
/// say which repository that is (it was deleted or moved, say): then nothing is left there for
/// `f` to collide with.
pub fn with_worktree_lock_in<T>(dir: &Path, f: impl FnOnce() -> T) -> T {
    match git_common_dir(dir) {
        Ok(common_dir) => with_worktree_lock(&common_dir, f),
        Err(_) => f(),
    }
}

/// A repository's lock, taken from [`LOCKS`] (or put there), until dropped.
struct TableEntry {
    common_dir: PathBuf,
    mutex: Arc<Mutex<()>>,
}

impl TableEntry {
    fn get(common_dir: &Path) -> Self {
        let mut table = crate::lock(&LOCKS);
        let shared = table
            .entry(common_dir.to_path_buf())
            .or_insert_with(|| SharedLock {
                mutex: Arc::new(Mutex::new(())),
                users: 0,
            });
        shared.users += 1;
        Self {
            common_dir: common_dir.to_path_buf(),
            mutex: Arc::clone(&shared.mutex),
        }
    }

    /// Takes the lock, waiting for whoever holds it.
    fn hold(&self) -> MutexGuard<'_, ()> {
        match self.mutex.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                #[cfg(any(test, feature = "testing"))]
                waits::waiting(&self.common_dir);
                crate::lock(&self.mutex)
            }
        }
    }
}

impl Drop for TableEntry {
    fn drop(&mut self) {
        // Counted out holding the table, as it was counted in, rather than by the `Arc`'s own
        // count: this entry's `Arc` goes only once this has returned and let go of the table, so
        // two entries going at once could each still count the other and leave the entry behind.
        let mut table = crate::lock(&LOCKS);
        if let Some(shared) = table.get_mut(&self.common_dir) {
            shared.users -= 1;
            if shared.users == 0 {
                table.remove(&self.common_dir);
            }
        }
    }
}

/// Runs git with `args` in `dir` and returns its output, trimmed, for a call made holding a
/// repository's worktree lock: without a terminal, and stopped with everything it started once
/// `timeout` passes, which lets go of the lock. Fails with the end of what git said, or with the
/// timeout.
pub fn locked_git(dir: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    run_git(dir, args, Some(timeout))
}

/// Runs git with `args` in `dir`, as [`locked_git`] does, with or without a time limit.
fn run_git(dir: &Path, args: &[&str], timeout: Option<Duration>) -> Result<String, String> {
    let mut command = ChildCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .new_session();
    if let Some(timeout) = timeout {
        command = command.timeout(timeout);
    }
    let output = command.run().map_err(|err| match err {
        ChildError::TimedOut { after, .. } => format!(
            "`git {}` didn't finish within {after:?}, so Bruk stopped it",
            args.join(" ")
        ),
        err => format!("couldn't run git: {err}"),
    })?;
    if output.success() {
        return Ok(output.stdout_text().trim().to_owned());
    }
    let stderr = output.stderr_text();
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    Err(if tail.is_empty() {
        format!("git {} failed", args.join(" "))
    } else {
        tail.trim_start_matches("fatal: ").to_owned()
    })
}

/// Adds a worktree of `repo` at `path` on a new branch from `commit`, for a run or a chat: the
/// branch `wanted`, or `wanted-2`, `wanted-3`, … when a branch by that name is taken. Returns the
/// branch.
///
/// It does what `git worktree add -b` does, in three steps, so that the repository's worktree lock
/// is held only for the first:
///
/// 1. Holding the lock: `git worktree add --no-checkout -b`, which registers the worktree under
///    `.git/worktrees/` and runs no hook.
/// 2. `git reset --hard --no-recurse-submodules` in the worktree, which checks it out, smudge
///    filters and Git LFS downloads included. When that fails, the worktree is removed again, so
///    nothing stays registered; the branch stays, as it does when `git worktree add` fails.
/// 3. The repository's `post-checkout` hook, run in the worktree with the null id, the new `HEAD`
///    and `1`, as `git worktree add` runs it, but with `GIT_DIR` set to the worktree's git
///    folder, as after a `git checkout` there. When it fails, so does the add, and the worktree
///    stays.
///
/// Steps 2 and 3 have no time limit, as `git worktree add` had none.
pub fn add_branch_worktree(
    repo: &Path,
    path: &Path,
    commit: &str,
    wanted: &str,
) -> Result<String, String> {
    add_worktree(repo, path, commit, Some(wanted), |_| Ok(()))
        .map(|branch| branch.unwrap_or_else(|| wanted.to_owned()))
}

/// Adds a worktree of `repo` at `path`, detached at `commit`, running none of the repository's
/// hooks: what a throwaway copy is made from, which nobody keeps. In the steps
/// [`add_branch_worktree`] takes, but the second only gets [`GIT_TIMEOUT`], and there's no third.
pub fn add_detached_worktree(repo: &Path, path: &Path, commit: &str) -> Result<(), String> {
    add_detached_worktree_then(repo, path, commit, |_| Ok(()))
}

/// [`add_detached_worktree`], calling `registered` with `path` once the worktree is registered and
/// the lock let go of, before it's checked out. When `registered` fails, the worktree is removed
/// again and the add fails.
pub(crate) fn add_detached_worktree_then(
    repo: &Path,
    path: &Path,
    commit: &str,
    registered: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    add_worktree(repo, path, commit, None, registered).map(drop)
}

/// Registers a worktree of `repo` at `path`, detached at `commit`, holding the repository's lock,
/// without checking it out or running any of the repository's hooks: for a copy whose files the
/// caller puts in itself, a parallel block's writing lane's (BRUK-176), which nobody keeps.
pub fn register_detached_worktree(repo: &Path, path: &Path, commit: &str) -> Result<(), String> {
    let common_dir = git_common_dir(repo)?;
    let path_arg = path.to_string_lossy().into_owned();
    let mut args = NO_HOOKS.to_vec();
    args.extend([
        "worktree",
        "add",
        "--quiet",
        "--no-checkout",
        "--detach",
        &path_arg,
        commit,
    ]);
    with_worktree_lock(&common_dir, || locked_git(repo, &args, GIT_TIMEOUT)).map(drop)
}

/// Removes Bruk's own scratch worktree at `path`, changes and all (BRUK-176): with
/// `git worktree remove --force` holding its repository's lock, or, should that fail, by deleting
/// its folder and pruning. A folder whose repository git can't find is just deleted, and one
/// that's gone already is left at that.
pub fn remove_scratch_worktree(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    match git_common_dir(path) {
        Ok(common_dir) => remove_half_made(&common_dir, &common_dir, path),
        Err(_) => {
            let _ = fs::remove_dir_all(path);
        }
    }
    if path.exists() {
        Err(format!("couldn't remove {}", path.display()))
    } else {
        Ok(())
    }
}

/// The hooks a throwaway copy runs: none.
const NO_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// [`add_branch_worktree`] with `branch`, else [`add_detached_worktree_then`].
fn add_worktree(
    repo: &Path,
    path: &Path,
    commit: &str,
    branch: Option<&str>,
    registered: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Option<String>, String> {
    let common_dir = git_common_dir(repo)?;
    let path_arg = path.to_string_lossy().into_owned();
    let branch = with_worktree_lock(&common_dir, || match branch {
        Some(wanted) => {
            let branch = unused_branch_name(repo, wanted);
            locked_git(
                repo,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--no-checkout",
                    "-b",
                    &branch,
                    &path_arg,
                    commit,
                ],
                GIT_TIMEOUT,
            )
            .map(|_| Some(branch))
        }
        None => {
            let mut args = NO_HOOKS.to_vec();
            args.extend([
                "worktree",
                "add",
                "--quiet",
                "--no-checkout",
                "--detach",
                &path_arg,
                commit,
            ]);
            locked_git(repo, &args, GIT_TIMEOUT).map(|_| None)
        }
    })?;
    let checked_out = registered(path).and_then(|()| {
        // A reset can run `post-index-change`, which a copy doesn't run either.
        let mut args = if branch.is_some() {
            Vec::new()
        } else {
            NO_HOOKS.to_vec()
        };
        args.extend(["reset", "--hard", "--no-recurse-submodules", "--quiet"]);
        let timeout = branch.is_none().then_some(GIT_TIMEOUT);
        run_git(path, &args, timeout).map(drop)
    });
    if let Err(err) = checked_out {
        remove_half_made(&common_dir, repo, path);
        return Err(err);
    }
    if branch.is_some() {
        run_post_checkout(path)?;
    }
    Ok(branch)
}

/// Runs the repository's `post-checkout` hook in the worktree at `path`, as `git worktree add`
/// runs it once it has checked the worktree out.
fn run_post_checkout(path: &Path) -> Result<(), String> {
    let head = run_git(path, &["rev-parse", "--verify", "HEAD"], Some(GIT_TIMEOUT))?;
    // As long as the repository's object ids: 40 characters, or 64 in a SHA-256 one.
    let null = "0".repeat(head.len());
    run_git(
        path,
        &[
            "hook",
            "run",
            "--ignore-missing",
            "post-checkout",
            "--",
            &null,
            &head,
            "1",
        ],
        None,
    )
    .map(drop)
}

/// Removes the worktree at `path` that couldn't be checked out, holding the lock: with
/// `git worktree remove --force`, or, should that fail, by deleting its folder without the lock and
/// pruning with it.
fn remove_half_made(common_dir: &Path, repo: &Path, path: &Path) {
    let path_arg = path.to_string_lossy().into_owned();
    let removed = with_worktree_lock(common_dir, || {
        locked_git(
            repo,
            &["worktree", "remove", "--force", &path_arg],
            GIT_WORKTREE_REMOVE_TIMEOUT,
        )
    });
    if let Err(err) = removed {
        log::warn!(
            target: "bruk::modules",
            "worktrees.half_made_remove_failed path={} error={err}",
            path.display()
        );
        let _ = fs::remove_dir_all(path);
        let _ = with_worktree_lock(common_dir, || {
            locked_git(repo, &["worktree", "prune"], GIT_TIMEOUT)
        });
    }
}

/// `wanted`, or `wanted-2`, `wanted-3`, … when `repo` already has a branch by that name (left
/// from an earlier run or chat, or someone else's). Which names are taken comes from asking git
/// for each, not from reading its error messages, which are in the user's language. Made holding
/// the lock, so that the name is still free as the worktree is added.
pub(crate) fn unused_branch_name(repo: &Path, wanted: &str) -> String {
    let taken = |name: &str| {
        locked_git(
            repo,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ],
            GIT_TIMEOUT,
        )
        .is_ok()
    };
    if !taken(wanted) {
        return wanted.to_owned();
    }
    (2..1000)
        .map(|n| format!("{wanted}-{n}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| {
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or_default();
            format!("{wanted}-{millis}")
        })
}

/// The common git dir of the repository whose worktree `entry` records
/// (`<common dir>/worktrees/<name>`, with its `.` and `..` worked out), made canonical, for
/// removing an entry whose worktree may be gone, so that git can't be asked. `None` when `entry`
/// isn't in a `worktrees` folder, or the repository is gone.
pub(crate) fn entry_common_dir(entry: &Path) -> Option<PathBuf> {
    let worktrees = entry.parent()?;
    if worktrees.file_name()? != "worktrees" {
        return None;
    }
    fs::canonicalize(worktrees.parent()?).ok()
}

/// What tests watch for: each time someone has to wait for a repository's worktree lock.
#[cfg(any(test, feature = "testing"))]
mod waits {
    use std::{
        path::{Path, PathBuf},
        sync::{Mutex, mpsc},
    };

    pub(super) static WATCHERS: Mutex<Vec<mpsc::Sender<PathBuf>>> = Mutex::new(Vec::new());

    /// Tells every watcher that someone waits for `common_dir`'s lock.
    pub(super) fn waiting(common_dir: &Path) {
        crate::lock(&WATCHERS).retain(|watcher| watcher.send(common_dir.to_path_buf()).is_ok());
    }
}

/// Each wait for a repository's worktree lock that starts after [`watch_worktree_lock_waits`], in
/// this process, so that a test can tell that something waits for a lock it holds, rather than
/// guess from how long it takes.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug)]
pub struct WorktreeLockWaits(std::sync::mpsc::Receiver<PathBuf>);

/// Starts watching for waits for repositories' worktree locks, until the watch is dropped.
#[cfg(any(test, feature = "testing"))]
pub fn watch_worktree_lock_waits() -> WorktreeLockWaits {
    let (watcher, waits) = std::sync::mpsc::channel();
    crate::lock(&waits::WATCHERS).push(watcher);
    WorktreeLockWaits(waits)
}

#[cfg(any(test, feature = "testing"))]
impl WorktreeLockWaits {
    /// Waits up to `limit` for someone to wait for the lock of the repository whose common git
    /// dir is `common_dir` ([`git_common_dir`]), and says whether someone did. Each wait counts
    /// once: a second call waits for another.
    pub fn wait_for(&self, common_dir: &Path, limit: Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        loop {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return false;
            };
            match self.0.recv_timeout(left) {
                Ok(waited) if waited == common_dir => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }

    /// How many waits for `common_dir`'s lock started since the last look, without waiting for
    /// any.
    pub fn count(&self, common_dir: &Path) -> usize {
        self.0
            .try_iter()
            .filter(|waited| waited == common_dir)
            .count()
    }
}

/// A repository's worktree lock, held through [`with_worktree_lock`] on a thread of its own until
/// released or dropped, for tests that show what waits for it.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug)]
pub struct HeldWorktreeLock {
    release: Option<std::sync::mpsc::Sender<()>>,
    holder: Option<std::thread::JoinHandle<()>>,
}

/// Takes the worktree lock of the repository whose common git dir is `common_dir`
/// ([`git_common_dir`]), waiting for it as anyone would, and holds it until the returned handle is
/// released or dropped.
#[cfg(any(test, feature = "testing"))]
pub fn hold_worktree_lock(common_dir: &Path) -> HeldWorktreeLock {
    let (held, taken) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let common_dir = common_dir.to_path_buf();
    let holder = std::thread::spawn(move || {
        with_worktree_lock(&common_dir, || {
            let _ = held.send(());
            // Until it's sent to, or dropped.
            let _ = released.recv();
        });
    });
    taken
        .recv()
        .expect("the thread holding the worktree lock ended before taking it");
    HeldWorktreeLock {
        release: Some(release),
        holder: Some(holder),
    }
}

#[cfg(any(test, feature = "testing"))]
impl HeldWorktreeLock {
    /// Lets go of the lock, once its thread has.
    pub fn release(mut self) {
        self.let_go();
    }

    fn let_go(&mut self) {
        drop(self.release.take());
        if let Some(holder) = self.holder.take() {
            let _ = holder.join();
        }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Drop for HeldWorktreeLock {
    fn drop(&mut self) {
        self.let_go();
    }
}

/// Whether the table has an entry for `common_dir`'s lock.
#[cfg(test)]
pub(crate) fn has_table_entry(common_dir: &Path) -> bool {
    crate::lock(&LOCKS).contains_key(common_dir)
}
