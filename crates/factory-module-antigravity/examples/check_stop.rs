//! Check sanitized Antigravity measurements without launching a provider.
#[path = "../tests/support/stop.rs"]
mod stop;

use std::{env, fs, process::ExitCode};

fn run() -> Result<(), &'static str> {
    let mut args = env::args_os().skip(1);
    let file = args.next();
    if args.next().is_some() {
        return Err("expected at most one capture");
    }
    let source = file
        .map(fs::read_to_string)
        .transpose()
        .map_err(|_| "unreadable capture")?;
    let totals = stop::check(source.as_deref().unwrap_or(stop::RETAINED))?;
    println!("{totals}");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("Stop check failed ({reason})");
            ExitCode::FAILURE
        }
    }
}
