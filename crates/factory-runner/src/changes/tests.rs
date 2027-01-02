use super::*;
use crate::git::run_git;
use factory_secrets::SecretRedactor;
use std::{fs, path::Path};

fn init(dir: &Path) {
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Reviewer"],
        &["config", "user.email", "review@example.invalid"],
        &["add", "."],
        &["commit", "-q", "--no-gpg-sign", "-m", "initial"],
    ] {
        run_git(dir, args).unwrap();
    }
}

fn fixture(change: &str) -> String {
    (1..=250)
        .map(|i| {
            if i == 223 || i <= 130 {
                format!("{change} {i}\n")
            } else {
                format!("base {i}\n")
            }
        })
        .collect()
}

#[test]
fn manual_recheck_needs_a_readable_checkout_but_allows_new_edits() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("book.txt");
    fs::write(&path, "First draft").unwrap();
    init(d.path());
    let base = Some("HEAD");
    let seal = ReviewSeal {
        coverage: Coverage::Complete,
        key: key(d.path(), base, std::iter::empty::<String>()),
        lane: None,
    };
    let check = |policy| verify(d.path(), base, &seal, policy);
    assert_eq!(check(CheckoutPolicy::Unchanged), Ok(()));
    fs::write(&path, "Polished by hand").unwrap();
    assert_eq!(check(CheckoutPolicy::Unchanged), Err(ReviewFailure::Stale));
    assert_eq!(check(CheckoutPolicy::RecheckEdits), Ok(()));
    assert_eq!(
        verify(
            d.path(),
            Some("missing"),
            &seal,
            CheckoutPolicy::RecheckEdits
        ),
        Err(ReviewFailure::Unavailable)
    );
}

#[test]
fn actual_delta_after_line_120_and_full_revert() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let path = dir.path().join("source file");
    fs::write(&path, fixture("base")).unwrap();
    init(dir.path());
    let redactor = SecretRedactor::empty();
    let capture = || Checkout::capture(dir.path(), Some("HEAD"), &scratch.path().join("index"));
    let initial = capture();
    fs::write(&path, fixture("edited")).unwrap();
    let a = capture();
    fs::write(
        &path,
        fixture("edited").replace("edited 223", "edited again 223"),
    )
    .unwrap();
    let b = capture();
    let (first, patch_a) = a.changes(&redactor, true);
    let (second, patch_b) = b.changes(&redactor, true);
    assert_eq!(first[0].additions, 131);
    assert_eq!(second[0].deletions, 131);
    assert_ne!(first[0].version, second[0].version);
    let pa = &patch_a[&first[0].version];
    let pb = &patch_b[&second[0].version];
    assert_eq!(pa[..120], pb[..120]);
    assert!(second[0].complete_patch(Some(pb)));
    assert!(!second[0].complete_patch(Some(&pb[..120])));
    let last = pb.iter().rfind(|l| l.old.is_none()).unwrap();
    assert_eq!(last.new, Some(223));
    assert_eq!(last.text, "edited again 223\n");
    let delta = b.since(&a, &redactor);
    assert_eq!((delta[0].additions, delta[0].deletions), (1, 1));
    assert_eq!(a.since(&initial, &redactor), first);
    fs::write(&path, fixture("base")).unwrap();
    let reverted = capture();
    assert!(reverted.changes(&redactor, true).0.is_empty());
    assert_eq!(reverted.since(&b, &redactor)[0].deletions, 131);
    assert!(reverted.since(&initial, &redactor).is_empty());
}

#[test]
fn rename_binary_mode_delete_untracked_and_multiline_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["old", "gone", "script"] {
        fs::write(root.join(name), name).unwrap();
    }
    init(root);
    run_git(root, &["config", "core.filemode", "true"]).unwrap();
    fs::rename(root.join("old"), root.join("new")).unwrap();
    fs::remove_file(root.join("gone")).unwrap();
    fs::write(root.join("binary"), [0, 1, 2]).unwrap();
    fs::write(root.join("untracked"), "sensitive\nmaterial\nlast line\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("script"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let redactor = SecretRedactor::from_raw_pairs([("demo".into(), "sensitive\nmaterial".into())]);
    let capture = |base| Checkout::capture(root, base, &scratch.path().join("index"));
    let checkout = capture(Some("HEAD"));
    assert_eq!(checkout.coverage, Coverage::Complete);
    let (files, patches) = checkout.changes(&redactor, true);
    let find = |name: &str| files.iter().find(|f| f.path == name).unwrap();
    assert!(find("binary").binary);
    assert_eq!(find("gone").mode, None);
    assert_eq!(find("new").renamed_from.as_deref(), Some("old"));
    #[cfg(unix)]
    assert_ne!(find("script").mode, find("script").before_mode);
    let lines = &patches[&find("untracked").version];
    assert_eq!(lines[2].new, Some(3));
    let saved = serde_json::to_string(&patches).unwrap();
    assert!(!saved.contains("sensitive") && !saved.contains("material"));
    assert_eq!(capture(Some("bad-base")).coverage, Coverage::Failed);
    assert_eq!(capture(None).coverage, Coverage::Unavailable);
    assert!(
        run_git(root, &["diff", "--cached", "--name-only"])
            .unwrap()
            .is_empty()
    );
}
#[test]
fn later_ambiguous_edits_and_a_reopened_gate_do_not_overwrite_prior_review() {
    use factory_workflows::changes::{Changes, File};
    let mut history = Changes::default();
    let change = |version: &str, owners: &[&str], gate: Option<&str>| Update {
        coverage: Coverage::Complete,
        key: version.into(),
        lane: None,
        attempts: Default::default(),
        merged: vec![],
        gate: gate.map(String::from),
        patches: Default::default(),
        writers: owners.iter().copied().map(String::from).collect(),
        files: if version.is_empty() {
            vec![]
        } else {
            vec![File {
                path: "script".into(),
                renamed_from: None,
                before_mode: None,
                mode: Some("100644".into()),
                binary: false,
                additions: 1,
                deletions: 0,
                version: version.into(),
                content: Some(version.into()),
            }]
        },
    };
    history.apply(&change("", &[], None));
    history.apply(&change("one", &["a"], Some("gate1")));
    history.apply(&change("two", &["b"], Some("gate2")));
    history.apply(&change("three", &["c", "d"], Some("gate1")));
    let restored: Changes =
        serde_json::from_str(&serde_json::to_string(&history).unwrap()).unwrap();
    assert_eq!(restored.gates["gate1"].key, "one");
    assert_eq!(restored.gates["gate2"].files[0].last, ["b"]);
    let current = &restored.latest.unwrap().files[0];
    assert_eq!(current.last, ["c", "d"]);
    assert_eq!(current.contributors, ["a", "b", "c", "d"]);
    history.apply(&change("external", &[], None));
    assert!(history.latest.as_ref().unwrap().files[0].last.is_empty());
    history.apply(&change("", &["undo"], None));
    assert!(history.latest.unwrap().files.is_empty());
}
