//! Print synthetic OTLP/HTTP request bodies, one per line, without a network.
#[path = "../tests/support/mod.rs"]
mod support;

use std::{
    env,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

use support::{batches, exporter, replay};

#[expect(
    clippy::disallowed_methods,
    reason = "Replay timestamps must be inside a disposable receiver's retention window."
)]
fn main() -> ExitCode {
    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        - 60_000_000_000;
    let mut args = env::args_os().skip(1);
    let value = args.next().unwrap_or_else(|| "all".into());
    let mode = value.to_str().unwrap_or_default();
    if args.next().is_some() || !matches!(mode, "all" | "replay" | "module" | "chat" | "managed") {
        eprintln!("usage: langfuse [replay|module|chat|managed|all]");
        return ExitCode::from(2);
    }
    if matches!(mode, "all" | "replay") {
        for body in replay::batches(start) {
            println!("{body}");
        }
    }
    if matches!(mode, "all" | "module") {
        println!("{}", exporter::payload(&batches::sample(start)));
    }
    if matches!(mode, "all" | "chat") {
        println!(
            "{}",
            exporter::payload(&batches::chat_sample(start + 2_000_000_000))
        );
    }
    if matches!(mode, "all" | "managed") {
        println!("{}", exporter::payload(&batches::managed(start)));
    }
    ExitCode::SUCCESS
}
