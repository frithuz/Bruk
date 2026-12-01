//! The login shell's `PATH` is asked for once and kept, and asked for again on refresh. The answer
//! lives in a static and the shell comes from `$SHELL`, which is process-wide, so this gets a test
//! binary of its own, with one test.

#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

use factory_types::child_process::{login_shell_path, refresh_login_shell_path};

#[test]
fn the_login_shell_is_asked_once_until_its_path_is_refreshed() {
    let dir = tempfile::tempdir().unwrap();
    let calls = dir.path().join("calls");
    let shell = dir.path().join("fake-shell");
    // Each time it's asked, the fake shell adds a line to `calls` and answers with a PATH that
    // says which time it was.
    fs::write(
        &shell,
        format!(
            r#"#!/bin/sh
echo asked >> '{calls}'
PATH="/opt/answer-$(wc -l < '{calls}' | tr -d ' ')/bin:/usr/bin:/bin"
export PATH
/bin/sh -c "$4"
"#,
            calls = calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
    // SAFETY: this binary's only test sets `SHELL` before anything reads it, and nothing else in
    // the process touches the environment meanwhile: the test harness is waiting for this test.
    unsafe { std::env::set_var("SHELL", &shell) };

    let asked = || fs::read_to_string(&calls).map_or(0, |text| text.lines().count());
    let answer = |n: usize| {
        vec![
            PathBuf::from(format!("/opt/answer-{n}/bin")),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ]
    };

    assert_eq!(login_shell_path().unwrap(), answer(1));
    assert_eq!(login_shell_path().unwrap(), answer(1));
    assert_eq!(asked(), 1, "the second call was answered from the cache");

    assert_eq!(refresh_login_shell_path().unwrap(), answer(2));
    assert_eq!(asked(), 2, "a refresh asks the shell again");
    assert_eq!(
        login_shell_path().unwrap(),
        answer(2),
        "and the new answer is kept"
    );
    assert_eq!(asked(), 2);
}
