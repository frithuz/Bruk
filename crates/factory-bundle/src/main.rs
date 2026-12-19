use std::path::Path;

use anyhow::{Result, bail};
use factory_bundle::{executable, verify, verify_image, verify_unsigned};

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
        _ => bail!("usage: factory-bundle executable PATH | verify[-image|-unsigned] CHANNEL PATH"),
    };
    println!("{}", path.display());
    Ok(())
}
