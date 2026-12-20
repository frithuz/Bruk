//! Exercise both public operations of the Swift tool without mounting a disk image.
#![cfg(target_os = "macos")]

mod finder;
mod volume;

use std::{path::Path, time::Duration};

use factory_types::{ChildCommand, ChildOutput};

fn run(cmd: ChildCommand) -> ChildOutput {
    let output = cmd.timeout(Duration::from_secs(60)).run().unwrap();
    assert!(!output.output_incomplete, "child left its pipes open");
    output
}

fn success(cmd: ChildCommand) -> Vec<u8> {
    let output = run(cmd);
    assert!(
        output.success(),
        "{}\n{}",
        output.stdout_text(),
        output.stderr_text()
    );
    output.stdout
}

fn repo() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn tool(dir: &Path) -> ChildCommand {
    let binary = dir.join("dmg");
    success(
        ChildCommand::new("/usr/bin/swiftc")
            .arg(repo().join("scripts/dmg.swift"))
            .arg("-o")
            .arg(&binary),
    );
    ChildCommand::new(binary)
        .env_remove("DMG_BASE_DISK_ICNS")
        .current_dir(dir)
}
