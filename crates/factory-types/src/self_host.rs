//! Tripwires for the Dev self-host subprocess, including any work on other threads.
//! They run before an open, so a read or a subsequently ignored error also fails the
//! exercise. No desktop, helper or test parent installs them.
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// The desktop and its descendants can use local sockets for MCP.
/// The offline exercises cannot open IP connections.
pub const OFFLINE: &str = "(version 1) (allow default) (deny network* (local ip) (remote ip))";

/// Relative to the verified Dev app's Contents directory.
pub const MODULE_FIXTURE: &str = "Helpers/bruk-dev-fixture";

static FIXTURE: OnceLock<OnceLock<PathBuf>> = OnceLock::new();

/// Deny all access during profile selection. Bind exactly once to the selected session.
#[cfg(bruk_dev)]
pub fn begin() -> impl FnOnce(&Path) {
    FIXTURE.set(OnceLock::new()).unwrap();
    |root| FIXTURE.get().unwrap().set(root.to_owned()).unwrap()
}

pub fn database(path: &Path) {
    check(path, "bruk.db");
}

pub fn modules(path: &Path) {
    check(path, "modules");
}

fn check(path: &Path, name: &str) {
    if let Some(profile) = FIXTURE.get()
        && !profile.get().is_some_and(|root| path == root.join(name))
    {
        external(name);
    }
}

pub fn external(service: &str) {
    if FIXTURE.get().is_some() {
        // Failing just one worker could leave the caller reporting success.
        eprintln!("Bruk Dev self-host failed (unexpected {service} access)");
        std::process::exit(1);
    }
}

/// Only the private Dev fixture can substitute hardware readings. OS and build
/// probes still run against the actual packaged host.
pub struct Machine {
    pub cpu: &'static str,
    pub cores: u16,
    pub installed: i64,
    pub available: i64,
}

static MACHINE: OnceLock<Machine> = OnceLock::new();

#[cfg(bruk_dev)]
pub fn simulate_machine(machine: Machine) {
    assert!(FIXTURE.get().and_then(OnceLock::get).is_some());
    assert!(MACHINE.set(machine).is_ok());
}

pub fn machine() -> Option<&'static Machine> {
    MACHINE.get()
}
