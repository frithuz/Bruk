use std::{env, path::PathBuf};

use anyhow::{Context, Result, ensure};
use factory_test_support::{interrupt, package_example};

const USAGE: &str =
    "usage: pnpm module:package OUTPUT [--example greeting|relay|archive|themes|vault]";

fn main() -> Result<()> {
    interrupt::listen_for_cancellation()?;
    let mut args = env::args_os().skip(1);
    let mut output = None;
    let mut example = None;
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        if arg == "--example" {
            ensure!(example.is_none(), USAGE);
            example = Some(
                args.next()
                    .and_then(|name| name.into_string().ok())
                    .context(USAGE)?,
            );
        } else if let Some(name) = arg.to_str().and_then(|s| s.strip_prefix("--example=")) {
            ensure!(example.is_none(), USAGE);
            example = Some(name.to_owned());
        } else {
            ensure!(
                output.is_none() && !arg.as_encoded_bytes().starts_with(b"-"),
                USAGE
            );
            output = Some(PathBuf::from(arg));
        }
    }
    let built = package_example(
        example.as_deref().unwrap_or("greeting"),
        &output.context(USAGE)?,
    )?;
    println!("{}", built.folder.display());
    println!("{}", built.zip.display());
    Ok(())
}
