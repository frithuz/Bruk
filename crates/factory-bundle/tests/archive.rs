#![cfg(target_os = "macos")]
#[path = "support/archive/mod.rs"]
mod archive;
#[path = "support/workflow.rs"]
mod workflow;

use anyhow::Result;
use factory_bundle::process;
use std::{env, path::PathBuf};

#[test]
#[ignore = "pnpm module:archive:packaged requires a receipted Dev bundle"]
fn packaged_archive() -> Result<()> {
    run(archive::CASES)
}

#[test]
#[ignore = "pnpm module:archive:collector requires the workspace Collector and a receipted Dev bundle"]
fn packaged_archive_collector() -> Result<()> {
    run(archive::COLLECTOR_CASES)
}

fn run(cases: &[&'static str]) -> Result<()> {
    process::listen_for_cancellation()?;
    let root = env::var_os("BRUK_DEV_CHECKOUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    let report = archive::exercise(&root, cases)?;
    println!("{report}");
    Ok(())
}
