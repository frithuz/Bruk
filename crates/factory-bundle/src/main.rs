mod licenses;
mod probe;
mod self_host_cli;

use std::path::Path;

use anyhow::{Result, bail};
use factory_bundle::process::listen_for_cancellation;
use factory_bundle::{executable, self_host, verify, verify_image, verify_unsigned};
use probe::{Probe, timeout};

fn main() -> Result<()> {
    listen_for_cancellation()?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let root = std::env::current_dir()?;
    let (from, args) = match args.as_slice() {
        ["--from", dir, args @ ..] => (Path::new(dir), args),
        args => (root.as_path(), args),
    };
    let path = match args {
        ["self-host", args @ ..] => return self_host_cli::run(&root, args),
        ["inputs"] => {
            println!("{}", self_host::inputs(&root)?);
            return Ok(());
        }
        ["receipt", inputs] => return self_host::write_receipt(&root, inputs),
        ["package-dev", args @ ..] => {
            if !self_host::valid_package_args(args) {
                eprintln!("usage: pnpm package [--verbose] [--arch <arch>]");
                std::process::exit(2);
            }
            return self_host::package(&root, args);
        }
        ["snapshot", dest, rest @ ..] if matches!(rest, [] | ["--build"]) => {
            let copy = self_host::snapshot(&root, &from.join(dest), !rest.is_empty())?;
            println!("{}", copy.digest());
            return Ok(());
        }
        ["check-copy", dest, digest] => self_host::check_copy(&root, &from.join(dest), digest)?,
        ["executable", bundle] => executable(&from.join(bundle))?,
        ["verify-image", channel, image] => return verify_image(channel, &from.join(image)),
        ["verify-unsigned", channel, bundle] => {
            verify_unsigned(&root, channel, &from.join(bundle))?
        }
        ["verify", channel, bundle] => verify(&root, channel, &from.join(bundle))?,
        ["startup", channel, image, version, rest @ ..] if rest.len() <= 1 => {
            let wait = timeout(rest.first().unwrap_or(&"20"))?;
            Probe::new(&from.join(image), wait)?.startup(channel, version)?;
            println!("{channel} helpers passed with absent and occupied profiles");
            return Ok(());
        }
        [operation @ ("relay" | "licenses"), rest @ ..] if rest.len() <= 2 => {
            let image = match rest.first() {
                Some(image) => from.join(image),
                None => verify(
                    &root,
                    "dev",
                    &root
                        .join(".nsh/out")
                        .join(format!("{}.app", factory_types::Channel::Dev.name())),
                )?,
            };
            let wait = timeout(rest.get(1).unwrap_or(&"30"))?;
            if *operation == "relay" {
                Probe::new(&image, wait)?.relay()?;
                println!(
                    "{} answers --bruk-mcp-relay as the relay to Bruk's own MCP server",
                    image.display()
                );
            } else {
                let version = std::env::var("RELEASE_VERSION").ok();
                let destination = std::env::var_os("BRUK_RELEASE_SBOM").map(|path| from.join(path));
                licenses::check(&image, wait, version.as_deref(), destination.as_deref())?;
                println!(
                    "{} prints the licenses of what it ships and its CycloneDX SBOM",
                    image.display()
                );
            }
            return Ok(());
        }
        _ => bail!(
            "usage: factory-bundle executable PATH | verify[-image|-unsigned] CHANNEL PATH | startup CHANNEL IMAGE VERSION [SECONDS] | relay|licenses [IMAGE [SECONDS]] | inputs | receipt DIGEST | package-dev [OPTIONS] | self-host [OPTIONS] | snapshot DEST [--build] | check-copy DEST DIGEST"
        ),
    };
    println!("{}", path.display());
    Ok(())
}
