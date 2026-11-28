//! `terminate_all_children` stops every child in the process, so it gets a test binary of its
//! own rather than running beside the unit tests' children.

#![cfg(unix)]

use std::{
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    time::Duration,
};

use factory_types::{ChildCommand, terminate_all_children};

#[test]
fn quitting_stops_every_child_and_kills_those_that_ignore_sigterm() {
    assert_eq!(terminate_all_children(Duration::from_millis(10)), 0);

    let polite = ChildCommand::new("/bin/sleep")
        .arg("30")
        .spawn_piped()
        .unwrap();
    let mut stubborn = ChildCommand::new("/bin/sh")
        .args(["-c", "trap '' TERM; echo ready; sleep 30"])
        .spawn_piped()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(stubborn.stdout.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "ready\n");

    assert_eq!(terminate_all_children(Duration::from_millis(300)), 1);
    assert_eq!(polite.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert_eq!(stubborn.wait().unwrap().signal(), Some(libc::SIGKILL));

    drop((polite, stubborn));
    assert_eq!(terminate_all_children(Duration::from_millis(10)), 0);
}
