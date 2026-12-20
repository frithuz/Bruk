//! Opt-in packaged Dev check. The output contains counts only.
use std::env;

use anyhow::{Result, bail};
use factory_bundle::{process, telemetry::viewer};

fn main() -> Result<()> {
    process::listen_for_cancellation()?;
    let mut args = env::args_os().skip(1);
    let rebuild = match (args.next(), args.next()) {
        (None, None) => false,
        (Some(arg), None) if arg == "--build" => true,
        _ => bail!("usage: langfuse_routes [--build]"),
    };
    let report = viewer::from_checkout(&env::current_dir()?, rebuild)?;
    println!("{}", report.summary);
    Ok(())
}
