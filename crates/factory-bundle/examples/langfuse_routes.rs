//! Opt-in packaged Dev check. The default output contains counts only.
use std::{env, fs, os::unix::fs::PermissionsExt, time::Duration};

use anyhow::{Result, bail};
use factory_bundle::{process, self_host, telemetry::viewer};

fn main() -> Result<()> {
    process::listen_for_cancellation()?;
    let mut rebuild = false;
    let mut payloads = false;
    for arg in env::args_os().skip(1) {
        match arg.to_str() {
            Some("--build") if !rebuild => rebuild = true,
            Some("--approved-bodies") if !payloads => payloads = true,
            _ => bail!("usage: langfuse_routes [--build] [--approved-bodies]"),
        }
    }
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let snapshot = self_host::snapshot(
        &env::current_dir()?,
        &temp.path().join("Private Dev.app"),
        rebuild,
    )?;
    let report = viewer::exercise(&snapshot, Duration::from_secs(95))?;
    if payloads {
        for body in report.approved {
            println!("{body}");
        }
    } else {
        println!("{}", report.summary);
    }
    Ok(())
}
