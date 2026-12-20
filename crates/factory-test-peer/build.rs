//! Cargo exposes CARGO_BIN_EXE only to tests in the same package. Instead
//! use the native executable Cargo already builds for this dev dependency.
//! Publish it once per build in OUT_DIR. Targeted tests and nextest can
//! install it without nested Cargo builds or guessing the target path.
#[path = "src/mode.rs"]
mod mode;
mod peer;

use std::{env, fs, path::Path};

use anyhow::{Result, ensure};
use mode::Peer;

fn main() -> Result<()> {
    let exe = env::current_exe()?;
    for mode in [
        Peer::Notes,
        Peer::Approval,
        Peer::Handshake,
        Peer::EarlySettings,
        Peer::ErrorHello,
        Peer::MalformedHello,
        Peer::SilentHello,
        Peer::SilentShutdown,
        Peer::HungCall,
        Peer::CancelCall,
        Peer::Lifecycle,
        Peer::Export,
        Peer::McpDiscovery,
        Peer::McpTracker,
    ] {
        if exe.file_name().is_some_and(|name| name == mode.name()) {
            return peer::run(mode);
        }
    }
    publish(&exe)
}

fn publish(exe: &Path) -> Result<()> {
    ensure!(
        env::var_os("CARGO_PKG_NAME").is_some_and(|name| name == env!("CARGO_PKG_NAME"))
            && env::current_dir()? == Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?,
        "unknown test peer mode"
    );
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=peer");
    println!("cargo::rerun-if-changed=src/mode.rs");
    let out = env::var_os("OUT_DIR").expect("Cargo build directory");
    fs::copy(exe, Path::new(&out).join("bruk-test-peer"))?;
    Ok(())
}
