//! Revisions are sampled at the boundary where Bruk sees a check or
//! presents a gate. A dirty tree is never associated with a later commit.
use super::StepEnv;
use crate::git::{diff_git_command, mark_untracked_files};
use factory_secrets::SecretRedactor;
use factory_workflow_runtime::audit::{Observation, sha256};
use std::{path::Path, time::Duration};

pub(super) fn oid(raw: &str) -> Option<&str> {
    (matches!(raw.len(), 40 | 64) && raw.bytes().all(|b| b.is_ascii_hexdigit())).then_some(raw)
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = diff_git_command(dir, args, None)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .timeout(Duration::from_secs(5))
        .run()
        .ok()?;
    (out.success() && !out.output_incomplete).then(|| out.stdout_text().trim_end().to_owned())
}

pub(super) fn tip(dir: &Path, reference: &str) -> Option<String> {
    let revision = git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            reference,
        ],
    )?;
    oid(&revision).map(str::to_owned)
}

// The diff's scratch index includes untracked files, even in parallel
// lanes. Don't persist another tree or any of its contents in Git.
fn snapshot(dir: &Path, head: &str) -> Option<String> {
    let tmp = tempfile::tempdir().ok()?;
    let index = tmp.path().join("index");
    mark_untracked_files(dir, &index).ok()?;
    let diff = diff_git_command(
        dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--full-index",
            head,
            "--",
        ],
        Some(&index),
    )
    .timeout(Duration::from_secs(5))
    .run()
    .ok()?;
    (diff.success() && !diff.output_incomplete && !diff.stdout.is_empty())
        .then(|| sha256(diff.stdout))
}

pub(super) fn capture(env: &StepEnv<'_>, mut fact: Observation) -> Observation {
    if let Some(base) = env.diff_base.commit.as_deref().and_then(oid) {
        fact = fact.field("base_revision", base);
    }
    let branch = format!("refs/heads/{}", env.request.default_branch);
    if let Some(base) = tip(&env.working_dir, &branch) {
        fact = fact.field("base_tip", base);
    }
    worktree(&env.working_dir, &env.redactor, fact)
}

fn worktree(dir: &Path, redactor: &SecretRedactor, mut fact: Observation) -> Observation {
    fact = fact
        .field("candidate_revision", "unknown")
        .field("dirty", "unknown");
    let Some(head) = tip(dir, "HEAD") else {
        return fact;
    };
    fact = commit(dir, &head, redactor, fact).field("worktree_head", &head);
    if let Some(changes) = git(dir, &["status", "--porcelain", "--untracked-files=normal"]) {
        if changes.is_empty() {
            if tip(dir, "HEAD").as_deref() == Some(&head) {
                fact = fact
                    .field("dirty", "false")
                    .field("candidate_revision", head);
            }
        } else {
            fact = fact.field("dirty", "true");
            if let Some(hash) = snapshot(dir, &head) {
                fact = fact.field("snapshot_sha256", hash);
            }
        }
    }
    fact
}

/// Parse the object's headers, not a formatted log (which can apply a
/// mailmap or start signature verification). Never export the raw object.
pub(super) fn commit(
    dir: &Path,
    revision: &str,
    redactor: &SecretRedactor,
    mut fact: Observation,
) -> Observation {
    let Some(raw) = git(dir, &["cat-file", "commit", revision]) else {
        return fact.field("git_signature", "unknown");
    };
    let mut signature = "unsigned";
    for line in raw.lines().take_while(|line| !line.is_empty()) {
        let Some((header, value)) = line.split_once(' ') else {
            continue;
        };
        match header {
            "tree" => {
                if let Some(tree) = oid(value) {
                    fact = fact.field("commit_tree", tree);
                }
            }
            "gpgsig" | "gpgsig-sha256" => signature = "unchecked",
            "author" | "committer" => {
                let Some((name, rest)) = value.rsplit_once(" <") else {
                    continue;
                };
                let Some((email, _)) = rest.split_once('>') else {
                    continue;
                };
                let (person, address) = if header == "author" {
                    ("author_name", "author_email")
                } else {
                    ("committer_name", "committer_email")
                };
                for (key, value) in [(person, name), (address, email)] {
                    if !value.is_empty()
                        && value.len() <= 254
                        && !value.chars().any(char::is_control)
                        && redactor.redact(value) == value
                    {
                        fact = fact.field(key, value);
                    }
                }
            }
            _ => (),
        }
    }
    fact.field("git_signature", signature)
        .field("git_identity_source", "git.commit")
        .field("git_identity_verification", "self_declared")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{git_ok, repo_with_origin};
    use std::fs;

    #[test]
    fn a_dirty_review_is_not_a_decision_on_a_later_commit() {
        let dir = tempfile::tempdir().unwrap();
        let (_, repo) = repo_with_origin(dir.path());
        let read = || {
            worktree(
                &repo,
                &SecretRedactor::empty(),
                Observation::new("review.snapshot", "gate", "confirmed"),
            )
            .fields
        };
        let first = read();
        assert_eq!(
            first["candidate_revision"],
            git_ok(&repo, &["rev-parse", "HEAD"])
        );
        assert_eq!(first["git_signature"], "unsigned");
        fs::write(repo.join("untracked"), "synthetic-secret-1").unwrap();
        let reviewed = read();
        fs::write(repo.join("untracked"), "synthetic-secret-2").unwrap();
        let edited = read();
        assert_eq!(reviewed["candidate_revision"], "unknown");
        assert_eq!(reviewed["dirty"], "true");
        assert_ne!(reviewed["snapshot_sha256"], edited["snapshot_sha256"]);
        assert!(!format!("{reviewed:?}").contains("synthetic-secret"));
        assert_eq!(git_ok(&repo, &["diff", "--cached", "--name-only"]), "");
        git_ok(&repo, &["add", "-A"]);
        git_ok(
            &repo,
            &[
                "commit",
                "--author=Editor <editor@example.test>",
                "-m",
                "secret commit message",
            ],
        );
        let published = read();
        assert_ne!(published["candidate_revision"], first["worktree_head"]);
        assert_eq!(published["author_name"], "Editor");
        assert_eq!(published["committer_name"], "Test");
        assert_eq!(published["git_identity_verification"], "self_declared");
        assert!(!format!("{published:?}").contains("secret commit"));
    }

    #[test]
    fn missing_checkout_and_signature_information_stay_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let fact = worktree(
            dir.path(),
            &SecretRedactor::empty(),
            Observation::new("shell.dispatch", "shell", "unknown"),
        );
        assert_eq!(fact.fields["candidate_revision"], "unknown");
        assert!(!fact.fields.contains_key("author_email"));
        assert!(oid("https://user:secret@github.com").is_none());
    }
}
