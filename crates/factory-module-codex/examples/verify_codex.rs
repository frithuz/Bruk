//! Verify synthetic Codex Responses and Bruk OTLP JSON lines offline.
#[path = "../tests/support/capture.rs"]
mod capture;

use std::{env, path::Path, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let (Some(folder), None) = (args.next(), args.next()) else {
        eprintln!("usage: verify_codex <capture-directory>");
        return ExitCode::from(2);
    };
    match capture::verify(Path::new(&folder)) {
        Ok(report) => {
            println!("{report}");
            ExitCode::SUCCESS
        }
        Err(reason) => {
            eprintln!("Codex capture check failed ({reason})");
            ExitCode::FAILURE
        }
    }
}
