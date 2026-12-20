//! Receivers for local, disposable module walkthroughs.
mod archive;
mod output;
mod relay;

use std::{env, sync::Arc};

use anyhow::{Context, Result, ensure};
use factory_test_support::interrupt;

const USAGE: &str = "usage: pnpm module:receive relay|archive [--port PORT]";

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let name = args.next().context(USAGE)?;
    if name == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut port = None;
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!("{USAGE}");
            return Ok(());
        }
        ensure!(port.is_none(), USAGE);
        let value = if arg == "--port" {
            args.next().and_then(|s| s.into_string().ok())
        } else {
            arg.to_str()
                .and_then(|s| s.strip_prefix("--port="))
                .map(String::from)
        }
        .context(USAGE)?;
        port = Some(value.parse::<u16>().context(USAGE)?);
    }
    interrupt::listen_for_cancellation()?;
    let output = Arc::new(output::Output::new()?);
    let (server, path) = match name.to_str() {
        Some("relay") => (
            relay::listen(port.unwrap_or(4319), output.clone())?,
            "/records",
        ),
        Some("archive") => (
            archive::listen(port.unwrap_or(4320), output.clone())?,
            "/archive",
        ),
        _ => anyhow::bail!(USAGE),
    };
    output.line(
        format_args!("Listening at http://{}{path}", server.address),
        None,
    )?;
    server.wait_until(interrupt::cancelled)
}
