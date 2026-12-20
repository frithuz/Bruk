//! Explicit disposable-project check. No host, credential or proxy setting
//! comes from a provider profile or inherited environment variable.
#[path = "../tests/support/langfuse/mod.rs"]
mod live;

use std::{
    env,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use factory_bundle::{process, telemetry::viewer};
use live::Mode;
use rustix::{
    event::{PollFd, PollFlags, poll},
    termios::{self, LocalModes, OptionalActions, Termios},
};
use zeroize::Zeroizing;

const USAGE: &str = "usage: langfuse_live <replay|module|chat|managed|routes> --port PORT [--build] [--secret-stdin] [--timeout SECONDS]";

struct Options {
    mode: Mode,
    port: u16,
    build: bool,
    stdin: bool,
    timeout: Duration,
}

fn options() -> Result<Options> {
    let mut args = env::args_os().skip(1);
    let mode = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("replay") => Mode::Replay,
        Some("module") => Mode::Module,
        Some("chat") => Mode::Chat,
        Some("managed") => Mode::Managed,
        Some("routes") => Mode::Routes,
        _ => bail!(USAGE),
    };
    let number = |value: Option<std::ffi::OsString>| {
        value
            .as_deref()
            .and_then(|s| s.to_str())
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|n| *n > 0)
            .context("expected a positive decimal port or timeout")
    };
    let mut port = None;
    let mut seconds = None;
    let mut build = false;
    let mut stdin = false;
    while let Some(option) = args.next() {
        match option.to_str() {
            Some("--port") if port.is_none() => port = Some(number(args.next())?),
            Some("--timeout") if seconds.is_none() => seconds = Some(number(args.next())?),
            Some("--build") if !build && mode == Mode::Routes => build = true,
            Some("--secret-stdin") if !stdin => stdin = true,
            _ => bail!(USAGE),
        }
    }
    let seconds = seconds.unwrap_or(120);
    ensure!(seconds <= 300, "timeout cannot exceed 300 seconds");
    Ok(Options {
        mode,
        port: port.context(USAGE)?,
        build,
        stdin,
        timeout: Duration::from_secs(seconds.into()),
    })
}

struct Prompt<'a>(&'a File, Termios);
impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(self.0, OptionalActions::Flush, &self.1);
        eprintln!();
    }
}

fn secret(mut input: &File, timeout: Duration) -> Result<Zeroizing<String>> {
    let _prompt = if input.is_terminal() {
        let previous = termios::tcgetattr(input)?;
        let mut hidden = previous.clone();
        hidden
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ECHONL);
        termios::tcsetattr(input, OptionalActions::Flush, &hidden)?;
        let guard = Prompt(input, previous);
        eprint!("Disposable bruk554 project secret: ");
        io::stderr().flush()?;
        Some(guard)
    } else {
        None
    };
    let start = Instant::now();
    let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
    loop {
        ensure!(!process::cancelled(), "cancelled");
        ensure!(
            start.elapsed() < timeout,
            "timed out waiting for project secret"
        );
        let mut watch = [PollFd::new(input, PollFlags::IN)];
        if poll(&mut watch, Some(&Duration::from_millis(100).try_into()?))? == 0 {
            continue;
        }
        let mut byte = [0; 1];
        if input.read(&mut byte)? == 0 || byte[0] == b'\n' {
            break;
        }
        ensure!(bytes.len() < 4096, "project secret too long");
        bytes.push(byte[0]);
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Ok(Zeroizing::new(
        std::str::from_utf8(&bytes)
            .context("invalid project secret")?
            .to_owned(),
    ))
}

fn main() -> Result<()> {
    let options = options()?;
    process::listen_for_cancellation()?;
    // Reserve the input before building or running anything. Only this client
    // keeps the close-on-exec descriptor. Even a build tool inheriting stdin
    // sees /dev/null, and no subprocess runs after we read the secret.
    let input = File::from(rustix::io::fcntl_dupfd_cloexec(io::stdin(), 3)?);
    ensure!(
        options.stdin || input.is_terminal(),
        "use --secret-stdin for non-interactive input"
    );
    rustix::stdio::dup2_stdin(File::open("/dev/null")?)?;
    let approved = if options.mode == Mode::Routes {
        viewer::from_checkout(&env::current_dir()?, options.build)?.approved
    } else {
        vec![]
    };
    let key = secret(&input, options.timeout)?;
    drop(input);
    let reports = live::check(
        options.mode,
        approved,
        options.port,
        &key,
        options.timeout,
        Duration::from_secs(1),
    )?;
    for report in reports {
        println!("{report}");
    }
    Ok(())
}
