#![cfg(target_os = "macos")]
mod metadata;
mod raw;
mod reports;
#[path = "../support/workflow.rs"]
mod workflow;

use anyhow::{Context, Result, ensure};
use factory_bundle::{
    process,
    self_host::{self, Mode, Snapshot},
};
use factory_test_support::{Collector, CollectorCapture, CollectorMode};
use factory_types::ChildCommand;
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const CASES: &[&str] = &[
    "large",
    "small",
    "logs",
    "document",
    "off",
    "revoke",
    "interrupt",
    "partial",
];
const EXAMPLES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/workflow-events"
);

fn private_dir() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

fn output(command: ChildCommand) -> Result<Vec<u8>> {
    let result = process::capture(command, Duration::from_secs(10), |_, _| Ok(()))?;
    ensure!(result.success(), "command failed with {}", result.status);
    Ok(result.stdout)
}

fn run(snapshot: &Snapshot, case: &str) -> Result<CollectorCapture> {
    let endpoint = Collector::start(match case {
        "interrupt" => CollectorMode::Interrupt,
        "partial" => CollectorMode::Partial,
        _ => CollectorMode::Export,
    })?;
    let before = (case == "document")
        .then(metadata::available_bytes)
        .transpose()?;
    let desktop = snapshot.launch(
        Mode::WorkflowEvents {
            case,
            collector: endpoint.address.port(),
        },
        Duration::from_secs(90),
    )?;
    let capture = endpoint.finish()?;
    let module: Value = serde_json::from_slice(&fs::read(desktop.profile.join("receiver.json"))?)?;
    raw::verify(case, &capture, &module, &desktop.profile, before)?;
    Ok(capture)
}

#[test]
#[ignore = "pnpm workflow:collector requires a signed Dev app and the workspace Collector"]
fn packaged_workflow_events() -> Result<()> {
    process::listen_for_cancellation()?;
    let checkout = env::var_os("BRUK_DEV_CHECKOUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .canonicalize()?;
    ensure!(
        checkout.join(".nsh/out/self-host.json").is_file(),
        "run pnpm package for a signed Dev app"
    );
    let temp = private_dir()?;
    let snapshot = self_host::snapshot(&checkout, &temp.path().join("Private Dev.app"), false)?;
    let mut complete = Vec::new();
    for &case in CASES {
        eprintln!("Checking workflow events {case}");
        let capture = run(&snapshot, case).with_context(|| format!("workflow events {case}"))?;
        if matches!(case, "large" | "small" | "logs") {
            complete.push((case, capture));
        }
    }
    // No profile, service, local journal or app is used to answer a query.
    drop(snapshot);
    temp.close()?;
    let report = reports::compare(&complete).context("comparing large, small and logs")?;
    println!("{report}");
    Ok(())
}
