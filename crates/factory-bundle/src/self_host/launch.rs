//! The Dev app reports its profile and services before receiving any options
//! on stdin. Keep that pipe open until exit. EOF requests cleanup of workers
//! supervised by the desktop in process groups of their own.
use std::{
    fs,
    io::{self, Read, Write},
    os::{fd::AsFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use factory_types::{Channel, ChildCommand, PipedChild, kill_process_tree};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use serde::Deserialize;
use tempfile::TempDir;
use thiserror::Error;
use uuid::Uuid;

use super::Snapshot;
use crate::{Inspection, InspectionFile, directory, process, regular};

const OFFLINE: &str = "(version 1) (allow default) (deny network* (local ip) (remote ip))";
const TICK: Duration = Duration::from_millis(15);
const MAX_EVENT: usize = 8192;

type Result<T> = std::result::Result<T, LaunchError>;

/// Diagnostics never contain command lines, child output, paths or credentials.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LaunchError {
    #[error("invalid self-host options")]
    Options,
    #[error("Dev snapshot verification failed")]
    Verification,
    #[error("could not prepare a private home")]
    Home,
    #[error("could not start Bruk Dev")]
    Start,
    #[error("self-host timed out")]
    Timeout,
    #[error("self-host cancelled")]
    Cancelled,
    #[error("missing or invalid ready event")]
    Ready,
    #[error("missing or invalid completion event")]
    Complete,
    #[error("unexpected profile or services")]
    Profile,
    #[error("failed to acknowledge readiness")]
    Acknowledge,
    #[error("unexpected output from Bruk Dev")]
    Output,
    #[error("Dev shutdown failed")]
    Exit,
    #[error("missing module checks or duplicate registration")]
    Modules,
    #[error("module or descendant still running after quit")]
    Descendants,
}

/// No Debug implementation. Archive credentials are sent only over stdin.
#[derive(Clone, Copy)]
pub enum Mode<'a> {
    Run {
        modules: bool,
        trace_links: bool,
    },
    Artifacts,
    Feature,
    Telemetry {
        case: &'a str,
        collector: u16,
        peer: u16,
    },
    WorkflowEvents {
        case: &'a str,
        collector: u16,
    },
    Archive {
        case: &'a str,
        peer: u16,
        http: u16,
        service: u16,
        barrier: u16,
        logs: u16,
        key: &'a str,
    },
}

impl Mode<'_> {
    fn flag(self) -> Option<&'static str> {
        Some(match self {
            Self::Run {
                trace_links: false, ..
            } => return None,
            Self::Run {
                trace_links: true, ..
            } => "--trace-links",
            Self::Artifacts => "--artifacts",
            Self::Feature => "--feature",
            Self::Telemetry { case: "viewer", .. } => "--telemetry-viewer",
            Self::Telemetry { .. } => "--telemetry",
            Self::WorkflowEvents {
                case: "document", ..
            } => "--document-events",
            Self::WorkflowEvents { .. } => "--workflow-events",
            Self::Archive { .. } => "--archive",
        })
    }

    fn options(self) -> Result<String> {
        let valid = |case: &str, ports: &[u16]| {
            (1..=32).contains(&case.len())
                && case.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                && !ports.contains(&0)
        };
        Ok(match self {
            Self::Run { modules: true, .. } => " modules".to_owned(),
            Self::Run { .. } | Self::Artifacts | Self::Feature => String::new(),
            Self::Telemetry {
                case,
                collector,
                peer,
            } if valid(case, &[collector, peer]) => format!(" {case} {collector} {peer}"),
            Self::WorkflowEvents { case, collector } if valid(case, &[collector]) => {
                format!(" {case} {collector}")
            }
            Self::Archive {
                case,
                peer,
                http,
                service,
                barrier,
                logs,
                key,
            } if valid(case, &[peer, http, service, barrier, logs])
                && key.len() == 32
                && key.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                format!(" {case} {peer} {http} {service} {barrier} {logs} {key}")
            }
            _ => return Err(LaunchError::Options),
        })
    }

    fn services(self) -> Vec<&'static str> {
        let mut services = vec!["fixture.offline"];
        if matches!(self, Self::WorkflowEvents { .. } | Self::Archive { .. }) {
            services.push("fixture.receiver");
        }
        if matches!(
            self,
            Self::Run {
                trace_links: true,
                ..
            } | Self::Telemetry { case: "viewer", .. }
                | Self::Archive { .. }
        ) {
            services.push("bruk.langfuse");
        }
        services.push("bruk.keychain");
        services
    }
}

/// A successful run keeps its disposable home alive while the caller reads the
/// profile. Dropping it removes the home, including any synthetic service data.
pub struct Run {
    _temp: TempDir,
    pub profile: PathBuf,
    pub pid: u32,
}

impl Snapshot {
    pub fn launch(&self, mode: Mode<'_>, timeout: Duration) -> Result<Run> {
        self.launch_cancellable(mode, timeout, &|| false)
    }

    pub fn launch_cancellable(
        &self,
        mode: Mode<'_>,
        timeout: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Run> {
        let stopped = std::cell::Cell::new(false);
        let stop = || {
            stopped.set(stopped.get() || process::cancelled() || cancelled());
            stopped.get()
        };
        if stop() {
            return Err(LaunchError::Cancelled);
        }
        let inspection = Inspection {
            cancelled: &stop,
            ..Inspection::default()
        };
        let image = super::check_copy_with(&self.checkout, &self.bundle, &self.digest, inspection)
            .map_err(|_| {
                if stop() {
                    LaunchError::Cancelled
                } else {
                    LaunchError::Verification
                }
            })?;
        launch(&image, mode, timeout, &stop)
    }
}

fn launch(
    image: &Path,
    mode: Mode<'_>,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<Run> {
    let options = mode.options()?;
    if timeout.is_zero() {
        return Err(LaunchError::Options);
    }
    let temp = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| LaunchError::Home)?;
    let home = temp.path().canonicalize().map_err(|_| LaunchError::Home)?;
    let work = home.join("tmp");
    fs::create_dir(&work).map_err(|_| LaunchError::Home)?;
    let token = Uuid::new_v4().simple().to_string();
    let command = if matches!(mode, Mode::Artifacts | Mode::Feature) {
        ChildCommand::new("/usr/bin/sandbox-exec")
            .args(["-p", OFFLINE])
            .arg(image)
    } else {
        ChildCommand::new(image)
    };
    let exchange = Exchange {
        deadline: Instant::now()
            .checked_add(timeout)
            .ok_or(LaunchError::Options)?,
        cancelled,
        token: &token,
        home: &home,
        services: mode.services(),
    };
    exchange.remaining()?;
    // Leave time for the EOF shutdown path before the supervisor's backstop.
    let mut child = command
        .args(["--self-host", &token])
        .args(mode.flag())
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("CFFIXED_USER_HOME", &home)
        .env("TMPDIR", &work)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .new_session()
        .timeout(timeout.saturating_add(Duration::from_secs(2)))
        .grace(Duration::ZERO)
        .spawn_piped()
        .map_err(|_| LaunchError::Start)?;
    let pid = child.pid();
    let result = exchange.run(&mut child, &options);
    drop(child.stdin.take());
    if result.is_err() {
        let _ = child.wait_timeout(Duration::from_millis(500));
    }
    // The leader is still unreaped. A successful exit can also leave helpers
    // behind, so reclaim this group on every path. Never signal a reported PID.
    kill_process_tree(pid);
    child
        .wait_timeout(Duration::from_secs(2))
        .ok()
        .flatten()
        .ok_or(LaunchError::Exit)?;
    drop(child);
    let profile = result?;
    exchange.remaining()?;
    // The app can still touch its data between reporting completion and
    // exiting. Only hand the caller a profile that survived shutdown.
    check_profile(&profile)?;
    if matches!(mode, Mode::Run { modules: true, .. }) {
        exchange.check_modules(&profile)?;
    }
    Ok(Run {
        _temp: temp,
        profile,
        pid,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    event: String,
    channel: String,
    token: String,
    pid: u32,
    profile: String,
    db: String,
    modules: Vec<String>,
    secrets: String,
}

fn check_profile(profile: &Path) -> Result<()> {
    if profile.canonicalize().ok().as_deref() != Some(profile)
        || regular(&profile.join("bruk.db")).is_err()
    {
        return Err(LaunchError::Profile);
    }
    Ok(())
}

struct Exchange<'a> {
    deadline: Instant,
    cancelled: &'a dyn Fn() -> bool,
    token: &'a str,
    home: &'a Path,
    services: Vec<&'static str>,
}

fn nonblocking(pipe: &impl AsFd) -> Result<()> {
    let flags = fcntl_getfl(pipe).map_err(|_| LaunchError::Start)?;
    fcntl_setfl(pipe, flags | OFlags::NONBLOCK).map_err(|_| LaunchError::Start)
}

fn read(pipe: &mut impl Read, buf: &mut [u8]) -> Result<Option<usize>> {
    match pipe.read(buf) {
        Ok(n) => Ok(Some(n)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(None)
        }
        Err(_) => Err(LaunchError::Output),
    }
}

impl Exchange<'_> {
    fn remaining(&self) -> Result<Duration> {
        if process::cancelled() || (self.cancelled)() {
            return Err(LaunchError::Cancelled);
        }
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or(LaunchError::Timeout)
    }

    fn poll(&self, child: &mut PipedChild) -> Result<Option<std::process::ExitStatus>> {
        // Discard stderr without retaining or exposing any of its contents.
        let mut bytes = [0; 16384];
        for _ in 0..8 {
            if !matches!(read(child.stderr.as_mut().unwrap(), &mut bytes)?, Some(1..)) {
                break;
            }
        }
        child
            .wait_timeout(self.remaining()?.min(TICK))
            .map_err(|_| LaunchError::Exit)
    }

    fn event(&self, child: &mut PipedChild, name: &str) -> Result<PathBuf> {
        let invalid = || {
            if name == "ready" {
                LaunchError::Ready
            } else {
                LaunchError::Complete
            }
        };
        let mut bytes = [0; MAX_EVENT];
        let mut used = 0;
        let mut exited = false;
        let event: Event = loop {
            self.remaining()?;
            match read(child.stdout.as_mut().unwrap(), &mut bytes[used..])? {
                None if !exited => exited = self.poll(child)?.is_some(),
                None | Some(0) => return Err(invalid()),
                Some(n) => {
                    used += n;
                    if bytes[..used].contains(&b'\n') {
                        // A second line cannot precede its acknowledgement.
                        if bytes[0] != b'{'
                            || bytes[used - 1] != b'\n'
                            || bytes[..used - 1].contains(&b'\n')
                        {
                            return Err(invalid());
                        }
                        break serde_json::from_slice(&bytes[..used]).map_err(|_| invalid())?;
                    }
                    if used == bytes.len() {
                        return Err(invalid());
                    }
                }
            }
        };
        if event.event != name
            || event.channel != "dev"
            || event.token != self.token
            || event.pid != child.pid()
        {
            return Err(invalid());
        }
        let id = Path::new(&event.profile)
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| Uuid::parse_str(name).ok())
            .ok_or(LaunchError::Profile)?;
        let profile = self
            .home
            .join("Library/Application Support")
            .join(Channel::Dev.name())
            .join("Sessions")
            .join(id.to_string());
        if profile.to_str() != Some(&event.profile)
            || profile.join("bruk.db").to_str() != Some(&event.db)
            || event.secrets != "memory"
            || event.modules != self.services
        {
            return Err(LaunchError::Profile);
        }
        check_profile(&profile)?;
        Ok(profile)
    }

    fn run(&self, child: &mut PipedChild, options: &str) -> Result<PathBuf> {
        nonblocking(child.stdin.as_ref().unwrap())?;
        nonblocking(child.stdout.as_ref().unwrap())?;
        nonblocking(child.stderr.as_ref().unwrap())?;
        let profile = self.event(child, "ready")?;
        self.remaining()?;
        if read(child.stdout.as_mut().unwrap(), &mut [0])?.is_some() {
            return Err(LaunchError::Acknowledge);
        }
        let line = format!("{}{options}\n", self.token);
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(line.as_bytes())
            .map_err(|_| LaunchError::Acknowledge)?;
        if self.event(child, "complete")? != profile {
            return Err(LaunchError::Profile);
        }
        loop {
            let status = self.poll(child)?;
            if matches!(read(child.stdout.as_mut().unwrap(), &mut [0])?, Some(1..)) {
                return Err(LaunchError::Output);
            }
            if let Some(status) = status {
                return status.success().then_some(profile).ok_or(LaunchError::Exit);
            }
        }
    }

    fn check_modules(&self, profile: &Path) -> Result<()> {
        let read_error = || self.remaining().err().unwrap_or(LaunchError::Modules);
        let folder = profile.join("modules");
        directory(&folder).map_err(|_| read_error())?;
        let mut pids = std::collections::HashSet::new();
        for (file, required) in [("parity.log", "start"), ("lifecycle.log", "helper")] {
            let path = folder.join(file);
            regular(&path).map_err(|_| read_error())?;
            let mut data = String::new();
            let cancelled = || process::cancelled() || (self.cancelled)();
            let inspection = Inspection {
                deadline: self.deadline,
                cancelled: &cancelled,
            };
            InspectionFile::open(&path, inspection)
                .map_err(|_| read_error())?
                .take(65537)
                .read_to_string(&mut data)
                .map_err(|_| read_error())?;
            if data.len() > 65536
                || data
                    .lines()
                    .filter(|row| row.starts_with(&format!("{required} ")))
                    .count()
                    != 1
            {
                return Err(LaunchError::Modules);
            }
            for line in data.lines() {
                let pid = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|p| p.parse::<i32>().ok())
                    .filter(|&p| p > 0)
                    .ok_or(LaunchError::Modules)?;
                pids.insert(pid);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = self.remaining()?;
            pids.retain(|&pid| {
                // SAFETY: signal 0 only checks liveness. Even a forged log
                // pointing at someone else's process cannot stop it.
                (unsafe { libc::kill(pid, 0) == 0 })
                    || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
            });
            if pids.is_empty() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(LaunchError::Descendants);
            }
            #[allow(
                clippy::disallowed_methods,
                reason = "poll the OS for reaping of orphaned fixture workers"
            )]
            std::thread::sleep(remaining.min(TICK));
        }
    }
}

#[cfg(test)]
mod tests;
