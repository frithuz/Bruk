//! The worktree lock and adding worktrees (BRUK-190).

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crate::{
    workspace::CopiesDir,
    worktrees::{
        GIT_TIMEOUT, add_branch_worktree, add_detached_worktree, entry_common_dir, git_common_dir,
        has_table_entry, hold_worktree_lock, locked_git, unused_branch_name,
        watch_worktree_lock_waits, with_worktree_lock,
    },
};

/// Longer than anything here takes, so that what never happens fails a test rather than hangs it.
const LIMIT: Duration = Duration::from_secs(30);

fn git_ok(dir: &Path, args: &[&str]) -> String {
    locked_git(dir, args, GIT_TIMEOUT).unwrap_or_else(|err| panic!("git {args:?}: {err}"))
}

/// A repository with a commit at `path`.
fn init_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git_ok(path, &["init", "--quiet", "--initial-branch=main"]);
    git_ok(path, &["config", "user.email", "test@example.com"]);
    git_ok(path, &["config", "user.name", "Test"]);
    git_ok(path, &["config", "commit.gpgsign", "false"]);
    fs::write(path.join("tracked.txt"), "committed\n").unwrap();
    git_ok(path, &["add", "."]);
    git_ok(path, &["commit", "--quiet", "-m", "init"]);
}

/// A repository with a commit, at `repo` in a temporary folder that has room for its worktrees.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    (temp, repo)
}

/// How many worktrees git lists for `repo`, its main checkout included.
fn worktrees(repo: &Path) -> usize {
    git_ok(repo, &["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}

/// Puts `script` in as the repository's hook `name`.
fn hook(repo: &Path, name: &str, script: &str) {
    let hooks = repo.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let path = hooks.join(name);
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs `f` on a thread of its own; what it returns comes on the receiver.
fn in_background<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (done, outcome) = mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(f());
    });
    outcome
}

/// A named pipe at `path`.
fn fifo(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success(), "mkfifo {}", path.display());
}

/// Whether the process `pid` is gone, waiting up to [`LIMIT`] for it to go.
#[allow(
    clippy::disallowed_methods,
    reason = "nothing tells a test when a process it didn't start ends, so it polls"
)]
fn gone(pid: &str) -> bool {
    let deadline = Instant::now() + LIMIT;
    while Instant::now() < deadline {
        let alive = Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !alive {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn a_repositorys_checkouts_and_their_folders_share_its_lock_and_a_submodule_has_its_own() {
    let (temp, repo) = repo();
    fs::create_dir_all(repo.join("sub/dir")).unwrap();
    let linked = temp.path().join("linked");
    add_detached_worktree(&repo, &linked, "HEAD").unwrap();
    let common = git_common_dir(&repo).unwrap();
    assert_eq!(common, fs::canonicalize(repo.join(".git")).unwrap());
    assert_eq!(git_common_dir(&repo.join("sub/dir")).unwrap(), common);
    assert_eq!(git_common_dir(&linked).unwrap(), common);
    // A worktree's entry names the same lock, so that it can go when its worktree is gone.
    assert_eq!(
        entry_common_dir(&common.join("worktrees/linked")),
        Some(common.clone())
    );
    assert_eq!(entry_common_dir(&common.join("elsewhere/linked")), None);
    assert_eq!(
        entry_common_dir(&temp.path().join("gone/.git/worktrees/x")),
        None
    );
    // Outside a repository there's none.
    assert!(git_common_dir(temp.path()).is_err());
    assert!(git_common_dir(&temp.path().join("gone")).is_err());

    let lib = temp.path().join("lib");
    init_repo(&lib);
    git_ok(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            &lib.to_string_lossy(),
            "vendor/lib",
        ],
    );
    let sub_common = git_common_dir(&repo.join("vendor/lib")).unwrap();
    assert_eq!(
        sub_common,
        fs::canonicalize(repo.join(".git/modules/vendor/lib")).unwrap()
    );

    // Holding the lock as the linked worktree names it keeps a worktree of the main checkout
    // waiting.
    let waits = watch_worktree_lock_waits();
    let held = hold_worktree_lock(&git_common_dir(&linked).unwrap());
    let (main, other) = (repo.clone(), temp.path().join("other"));
    let add = in_background(move || add_detached_worktree(&main, &other, "HEAD"));
    assert!(waits.wait_for(&common, LIMIT), "the add never waited");
    assert!(add.try_recv().is_err(), "the add went ahead of the lock");
    held.release();
    add.recv_timeout(LIMIT).unwrap().unwrap();
    assert_eq!(worktrees(&repo), 3);
}

#[test]
fn a_locks_entry_goes_once_nobody_holds_or_waits_for_it_and_a_panic_poisons_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let key = fs::canonicalize(temp.path()).unwrap();
    assert!(!has_table_entry(&key));
    with_worktree_lock(&key, || assert!(has_table_entry(&key)));
    assert!(!has_table_entry(&key));

    // Held, and waited for: it stays until both are done.
    let waits = watch_worktree_lock_waits();
    let held = hold_worktree_lock(&key);
    let waiting = key.clone();
    let waiter = in_background(move || with_worktree_lock(&waiting, || "ran"));
    assert!(waits.wait_for(&key, LIMIT));
    assert!(has_table_entry(&key));
    held.release();
    assert_eq!(waiter.recv_timeout(LIMIT).unwrap(), "ran");
    assert!(!has_table_entry(&key));

    // Its holder panics while someone waits: they get the lock all the same.
    let (taken, held) = mpsc::channel();
    let (panic_now, go) = mpsc::channel::<()>();
    let panicking = key.clone();
    let holder = thread::spawn(move || {
        with_worktree_lock(&panicking, || {
            taken.send(()).unwrap();
            let _ = go.recv();
            panic!("a holder that panics");
        })
    });
    held.recv_timeout(LIMIT).unwrap();
    let waiting = key.clone();
    let waiter = in_background(move || with_worktree_lock(&waiting, || "ran"));
    assert!(waits.wait_for(&key, LIMIT));
    panic_now.send(()).unwrap();
    assert!(holder.join().is_err());
    assert_eq!(waiter.recv_timeout(LIMIT).unwrap(), "ran");
    assert!(!has_table_entry(&key));
}

#[test]
fn a_branch_worktree_runs_post_checkout_as_git_worktree_add_runs_it() {
    let (temp, repo) = repo();
    git_ok(&repo, &["branch", "agent/run"]);
    let said = temp.path().join("hook.out");
    hook(
        &repo,
        "post-checkout",
        &format!(
            "echo \"$1 $2 $3 $(pwd -P) $GIT_DIR\" > '{}'",
            said.display()
        ),
    );
    let path = temp.path().join("wt");

    // The name is taken, so it gets a number.
    let branch = add_branch_worktree(&repo, &path, "HEAD", "agent/run").unwrap();
    assert_eq!(branch, "agent/run-2");
    let head = git_ok(&repo, &["rev-parse", "HEAD"]);
    let path = fs::canonicalize(&path).unwrap();
    let git_dir = fs::canonicalize(repo.join(".git/worktrees/wt")).unwrap();
    assert_eq!(
        fs::read_to_string(&said).unwrap().trim(),
        format!(
            "{} {head} 1 {} {}",
            "0".repeat(40),
            path.display(),
            git_dir.display()
        )
    );
    assert_eq!(
        fs::read_to_string(path.join("tracked.txt")).unwrap(),
        "committed\n"
    );
    assert_eq!(
        git_ok(&path, &["symbolic-ref", "--short", "HEAD"]),
        "agent/run-2"
    );
    assert_eq!(git_ok(&path, &["status", "--porcelain"]), "");
}

#[test]
fn a_failing_post_checkout_fails_the_add_and_the_worktree_stays() {
    let (temp, repo) = repo();
    hook(
        &repo,
        "post-checkout",
        "echo 'the hook says no' >&2\nexit 1",
    );
    let path = temp.path().join("wt");
    let err = add_branch_worktree(&repo, &path, "HEAD", "agent/chat-x").unwrap_err();
    assert!(err.contains("the hook says no"), "{err}");
    assert!(path.join("tracked.txt").is_file());
    assert_eq!(worktrees(&repo), 2);
}

#[test]
fn a_checkout_that_fails_leaves_no_worktree_registered() {
    let (temp, repo) = repo();
    // A smudge filter that fails, as a Git LFS download can.
    fs::write(repo.join(".gitattributes"), "*.txt filter=broken\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "--quiet", "-m", "attributes"]);
    git_ok(&repo, &["config", "filter.broken.smudge", "false"]);
    git_ok(&repo, &["config", "filter.broken.required", "true"]);

    let path = temp.path().join("wt");
    add_branch_worktree(&repo, &path, "HEAD", "agent/broken").unwrap_err();
    assert!(!path.exists());
    assert_eq!(worktrees(&repo), 1);
    // The branch stays, as it does when `git worktree add` fails.
    git_ok(
        &repo,
        &["show-ref", "--verify", "--quiet", "refs/heads/agent/broken"],
    );

    let copy = temp.path().join("copy");
    add_detached_worktree(&repo, &copy, "HEAD").unwrap_err();
    assert!(!copy.exists());
    assert_eq!(worktrees(&repo), 1);
}

#[test]
fn a_detached_worktree_runs_none_of_the_repositorys_hooks() {
    let (temp, repo) = repo();
    let ran = temp.path().join("ran");
    for name in ["post-checkout", "post-index-change"] {
        hook(&repo, name, &format!("echo {name} >> '{}'", ran.display()));
    }
    let path = temp.path().join("copy");
    add_detached_worktree(&repo, &path, "HEAD").unwrap();
    assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
    assert_eq!(
        fs::read_to_string(path.join("tracked.txt")).unwrap(),
        "committed\n"
    );
    // Detached.
    assert!(locked_git(&path, &["symbolic-ref", "--quiet", "HEAD"], GIT_TIMEOUT).is_err());
    assert_eq!(git_ok(&path, &["status", "--porcelain"]), "");
}

#[test]
fn copies_and_worktrees_are_made_while_a_branch_worktrees_post_checkout_waits() {
    let (temp, repo) = repo();
    // The hook says it started through one named pipe, then waits at another until the test lets
    // it go on.
    let started = temp.path().join("started");
    let go_on = temp.path().join("go-on");
    fifo(&started);
    fifo(&go_on);
    hook(
        &repo,
        "post-checkout",
        &format!(
            "echo started > '{}'\nread _ < '{}'",
            started.display(),
            go_on.display()
        ),
    );
    let hook_started = {
        let started = started.clone();
        in_background(move || fs::read_to_string(started).unwrap())
    };
    let add = {
        let (repo, path) = (repo.clone(), temp.path().join("chat"));
        in_background(move || add_branch_worktree(&repo, &path, "HEAD", "agent/chat"))
    };
    assert_eq!(hook_started.recv_timeout(LIMIT).unwrap(), "started\n");

    // Meanwhile, a throwaway copy of the repository, and another worktree of it.
    let copy = {
        let (repo, copies) = (repo.clone(), CopiesDir::new(temp.path().join("copies")));
        in_background(move || copies.copy(&repo, Some("helper")))
    };
    let copy = copy
        .recv_timeout(LIMIT)
        .expect("the copy waited for the hook")
        .unwrap();
    let other = {
        let (repo, path) = (repo.clone(), temp.path().join("other"));
        in_background(move || add_detached_worktree(&repo, &path, "HEAD"))
    };
    other
        .recv_timeout(LIMIT)
        .expect("the worktree waited for the hook")
        .unwrap();
    assert!(add.try_recv().is_err(), "the hook didn't wait");

    fs::write(&go_on, "go\n").unwrap();
    assert_eq!(add.recv_timeout(LIMIT).unwrap().unwrap(), "agent/chat");
    drop(copy);
    assert_eq!(worktrees(&repo), 3);
}

#[test]
fn a_locked_git_call_past_its_timeout_is_stopped_and_the_next_operation_goes_ahead() {
    let (temp, repo) = repo();
    let common = git_common_dir(&repo).unwrap();
    let pid_file = temp.path().join("hang.pid");
    // A git command that hangs, through a shell git starts.
    let alias = format!(
        "alias.hang=!echo $$ > '{}'; exec sleep 30",
        pid_file.display()
    );
    let waits = watch_worktree_lock_waits();
    let (taken, held) = mpsc::channel();
    let hanging = {
        let (repo, common) = (repo.clone(), common.clone());
        in_background(move || {
            with_worktree_lock(&common, || {
                taken.send(()).unwrap();
                // Queue the next operation before starting the timeout. Git still needs
                // time to launch the alias and let its shell record its pid.
                assert!(waits.wait_for(&common, LIMIT), "the next add never waited");
                locked_git(&repo, &["-c", &alias, "hang"], Duration::from_secs(2))
            })
        })
    };
    held.recv_timeout(LIMIT).unwrap();
    let next = {
        let (repo, path) = (repo.clone(), temp.path().join("next"));
        in_background(move || add_detached_worktree(&repo, &path, "HEAD"))
    };
    let err = hanging.recv_timeout(LIMIT).unwrap().unwrap_err();
    assert!(err.contains("didn't finish within"), "{err}");
    next.recv_timeout(LIMIT).unwrap().unwrap();
    assert_eq!(worktrees(&repo), 2);
    let pid = fs::read_to_string(&pid_file).unwrap();
    assert!(gone(pid.trim()), "what git started outlived its timeout");
}

#[test]
fn other_repositories_and_a_repository_and_its_submodule_dont_wait_on_each_other() {
    let (temp, repo) = repo();
    let lib = temp.path().join("lib");
    init_repo(&lib);
    git_ok(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "--quiet",
            &lib.to_string_lossy(),
            "vendor/lib",
        ],
    );
    git_ok(&repo, &["commit", "--quiet", "-m", "submodule"]);
    let sub = repo.join("vendor/lib");
    let other = temp.path().join("other");
    init_repo(&other);
    let common = git_common_dir(&repo).unwrap();
    let sub_common = git_common_dir(&sub).unwrap();
    let other_common = git_common_dir(&other).unwrap();
    let waits = watch_worktree_lock_waits();

    // Holding the repository's lock, another repository's worktree comes and goes, and so does a
    // copy of the submodule's checkout.
    let held = hold_worktree_lock(&common);
    let added = {
        let (other, path) = (other.clone(), temp.path().join("other-wt"));
        in_background(move || add_branch_worktree(&other, &path, "HEAD", "agent/other"))
    };
    added
        .recv_timeout(LIMIT)
        .expect("another repository's worktree waited")
        .unwrap();
    let copy = {
        let (sub, copies) = (sub.clone(), CopiesDir::new(temp.path().join("copies")));
        in_background(move || copies.copy(&sub, Some("sub")))
    };
    let copy = copy
        .recv_timeout(LIMIT)
        .expect("the submodule's copy waited for its superproject")
        .unwrap();
    let dropped = in_background(move || drop(copy));
    dropped
        .recv_timeout(LIMIT)
        .expect("the submodule's copy waited for its superproject to go");
    held.release();

    // Holding the submodule's lock, the repository's own worktree comes.
    let held = hold_worktree_lock(&sub_common);
    let added = {
        let (repo, path) = (repo.clone(), temp.path().join("repo-wt"));
        in_background(move || add_detached_worktree(&repo, &path, "HEAD"))
    };
    added
        .recv_timeout(LIMIT)
        .expect("the superproject's worktree waited for its submodule")
        .unwrap();
    held.release();

    for key in [&common, &sub_common, &other_common] {
        assert_eq!(waits.count(key), 0, "{}", key.display());
    }
    assert_eq!(worktrees(&repo), 2);
    assert_eq!(worktrees(&sub), 1);
    assert_eq!(worktrees(&other), 2);
}

#[test]
fn branch_names_skip_those_git_has() {
    let (_temp, repo) = repo();
    git_ok(&repo, &["branch", "agent/chat-fix"]);
    git_ok(&repo, &["branch", "agent/chat-fix-2"]);
    assert_eq!(
        unused_branch_name(&repo, "agent/chat-new"),
        "agent/chat-new"
    );
    assert_eq!(
        unused_branch_name(&repo, "agent/chat-fix"),
        "agent/chat-fix-3"
    );
}
