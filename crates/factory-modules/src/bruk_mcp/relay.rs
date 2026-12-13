//! The helper that relays Bruk's own MCP server between an agent and the app: the agent starts it
//! as a stdio MCP server, and it passes what comes in on stdin to the session's socket and what
//! comes back to stdout, after sending the session's token.

use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

use factory_module_api::agent::BRUK_MCP_TOKEN_ENV;

/// The argument that starts Bruk's own binary as the relay: `<app> --bruk-mcp-relay <socket>`.
pub const MCP_RELAY_FLAG: &str = "--bruk-mcp-relay";

/// Whether this process has looked for [`MCP_RELAY_FLAG`] ([`McpRelay::run_if_asked`]), as every
/// entry point of the app does before anything else: its binary, started with the flag, runs the
/// relay rather than the app.
static LOOKED_FOR_FLAG: AtomicBool = AtomicBool::new(false);

/// How agents start the relay: a program, and the arguments that go before the socket's path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRelay {
    program: PathBuf,
    args: Vec<String>,
}

impl McpRelay {
    pub fn new<I, S>(program: impl Into<PathBuf>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// The running binary in helper mode (`<binary> --bruk-mcp-relay <socket>`): what the app
    /// gives agents. Only once this process has called [`McpRelay::run_if_asked`], which the app's
    /// entry points do first thing (`factory-desktop`'s `main`, and `factory-app`'s native
    /// module in the builds `nsh` makes), so that the binary is known to answer as the relay. An
    /// error otherwise: started with the flag, a binary that never looks for it would open a second
    /// Bruk instead.
    pub fn current_exe() -> io::Result<Self> {
        if !LOOKED_FOR_FLAG.load(Ordering::SeqCst) {
            return Err(io::Error::other(format!(
                "this binary doesn't look for {MCP_RELAY_FLAG} before it starts, so it can't be the relay"
            )));
        }
        Ok(Self::new(std::env::current_exe()?, [MCP_RELAY_FLAG]))
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The relay's arguments for `socket`.
    pub(crate) fn args_for(&self, socket: &Path) -> Vec<String> {
        let mut args = self.args.clone();
        args.push(socket.display().to_string());
        args
    }

    /// Runs the relay when this process was started in helper mode (`<binary> --bruk-mcp-relay
    /// <socket>`), and returns its exit code. `None` otherwise: start the app as usual. Call it
    /// first thing in `main`, or wherever the binary's code starts, before anything reads the
    /// arguments, stdin or stdout. Once it has been called, [`McpRelay::current_exe`] gives this
    /// binary as the relay.
    pub fn run_if_asked() -> Option<i32> {
        LOOKED_FOR_FLAG.store(true, Ordering::SeqCst);
        let mut args = std::env::args_os().skip(1);
        if args.next()? != MCP_RELAY_FLAG {
            return None;
        }
        Some(relay_main(args))
    }
}

/// The relay: `args` holds the socket's path, and the token comes from `BRUK_MCP_TOKEN`. Connects,
/// sends the token and a line break, then copies stdin to the socket and the socket to stdout until
/// either closes. Returns the exit code: 0 once either side has closed, 1 when Bruk can't be
/// reached, 2 when it was started wrong. Exit the process with it: a copy may still be waiting.
pub fn relay_main(args: impl IntoIterator<Item = OsString>) -> i32 {
    factory_logging::system_log::init("mcp_relay");
    let Some(socket) = args.into_iter().next() else {
        log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=missing_socket");
        eprintln!("bruk-mcp-relay: usage: bruk-mcp-relay <socket>");
        return 2;
    };
    let token = match std::env::var(BRUK_MCP_TOKEN_ENV) {
        Ok(token) if !token.is_empty() => token,
        _ => {
            log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=missing_token");
            eprintln!("bruk-mcp-relay: {BRUK_MCP_TOKEN_ENV} isn't set");
            return 2;
        }
    };
    let socket = PathBuf::from(socket);
    let stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(err) => {
            log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=connect err={err}");
            eprintln!(
                "bruk-mcp-relay: couldn't reach Bruk at {}: {err}",
                socket.display()
            );
            return 1;
        }
    };
    let (Ok(mut to_bruk), Ok(from_bruk)) = (stream.try_clone(), stream.try_clone()) else {
        log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=clone");
        eprintln!("bruk-mcp-relay: couldn't use the connection to Bruk");
        return 1;
    };
    if to_bruk
        .write_all(format!("{token}\n").as_bytes())
        .and_then(|()| to_bruk.flush())
        .is_err()
    {
        log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=handshake");
        eprintln!("bruk-mcp-relay: Bruk closed the connection");
        return 1;
    }
    drop(token);
    let (done, finished) = mpsc::channel();
    let out_done = done.clone();
    let spawned = thread::Builder::new()
        .name("bruk-mcp-relay-out".to_owned())
        .spawn(move || {
            pump(from_bruk, io::stdout());
            let _ = out_done.send(());
        })
        .and_then(|_| {
            thread::Builder::new()
                .name("bruk-mcp-relay-in".to_owned())
                .spawn(move || {
                    pump(io::stdin(), to_bruk);
                    let _ = done.send(());
                })
        });
    if spawned.is_err() {
        log::error!(target: "bruk::mcp", "bruk_mcp.relay_failed reason=spawn");
        eprintln!("bruk-mcp-relay: couldn't start relaying");
        return 1;
    }
    let _ = finished.recv();
    let _ = stream.shutdown(std::net::Shutdown::Both);
    0
}

/// Copies `from` to `to`, flushing every read, until `from` ends or either fails.
fn pump(mut from: impl Read, mut to: impl Write) {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                if to
                    .write_all(&buffer[..read])
                    .and_then(|()| to.flush())
                    .is_err()
                {
                    return;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}
