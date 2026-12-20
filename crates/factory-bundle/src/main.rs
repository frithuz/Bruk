mod licenses;
mod probe;

use std::path::Path;

use anyhow::{Result, bail};
use factory_bundle::{executable, verify, verify_image, verify_unsigned};
use probe::{Probe, listen_for_cancellation, timeout};

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let root = std::env::current_dir()?;
    let (from, args) = match args.as_slice() {
        ["--from", dir, args @ ..] => (Path::new(dir), args),
        args => (root.as_path(), args),
    };
    let path = match args {
        ["executable", bundle] => executable(&from.join(bundle))?,
        ["verify-image", channel, image] => return verify_image(channel, &from.join(image)),
        ["verify-unsigned", channel, bundle] => {
            verify_unsigned(&root, channel, &from.join(bundle))?
        }
        ["verify", channel, bundle] => verify(&root, channel, &from.join(bundle))?,
        ["startup", channel, image, version, rest @ ..] if rest.len() <= 1 => {
            listen_for_cancellation()?;
            let wait = timeout(rest.first().unwrap_or(&"20"))?;
            Probe::new(&from.join(image), wait)?.startup(channel, version)?;
            println!("{channel} helpers passed with absent and occupied profiles");
            return Ok(());
        }
        [operation @ ("relay" | "licenses"), rest @ ..] if rest.len() <= 2 => {
            listen_for_cancellation()?;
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
            "usage: factory-bundle executable PATH | verify[-image|-unsigned] CHANNEL PATH | startup CHANNEL IMAGE VERSION [SECONDS] | relay|licenses [IMAGE [SECONDS]]"
        ),
    };
    println!("{}", path.display());
    Ok(())
}
