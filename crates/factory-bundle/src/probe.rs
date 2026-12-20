//! Dynamic checks only. Each probe runs inside a disposable home, outside the checkout.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use factory_types::{Channel, ChildCommand, ChildOutput, kill_process_tree};
use serde_json::Value;
use tempfile::TempDir;

static CANCELLED: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}

pub fn listen_for_cancellation() -> Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler has C signal ABI and only stores to a static atomic.
        let previous = unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}

pub fn timeout(seconds: &str) -> Result<Duration> {
    let value = seconds
        .parse::<f64>()
        .with_context(|| format!("'{seconds}' isn't a number of seconds to wait"))?;
    let delay = Duration::try_from_secs_f64(value)?;
    ensure!(
        !delay.is_zero() && Instant::now().checked_add(delay).is_some(),
        "invalid timeout"
    );
    Ok(delay)
}

fn drain(mut stream: impl Read + Send + 'static) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stream.read_to_end(&mut bytes).map(|_| bytes);
        let _ = send.send(result);
    });
    recv
}

pub struct Probe {
    _temp: TempDir,
    home: PathBuf,
    image: PathBuf,
    timeout: Duration,
}

impl Probe {
    pub fn new(image: &Path, timeout: Duration) -> Result<Self> {
        factory_bundle::check_executable(image)
            .with_context(|| format!("no executable at {}", image.display()))?;
        let temp = tempfile::tempdir()?;
        Ok(Self {
            home: temp.path().canonicalize()?,
            _temp: temp,
            image: image.canonicalize()?,
            timeout,
        })
    }

    pub fn run(&self, args: &[&str]) -> Result<ChildOutput> {
        ensure!(!cancelled(), "cancelled");
        let mut child = ChildCommand::new(&self.image)
            .args(args.iter().copied())
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", &self.home)
            .env("CFFIXED_USER_HOME", &self.home)
            .env("BRUK_HOME", self.home.join("Data"))
            .env("BRUK_MCP_TOKEN", "fixture")
            .current_dir(&self.home)
            .new_session()
            .timeout(self.timeout)
            .grace(Duration::ZERO)
            .spawn_piped()?;
        let stdout = drain(child.stdout.take().unwrap());
        let stderr = drain(child.stderr.take().unwrap());
        let outcome = (|| -> Result<_> {
            let mut stdin = child.stdin.take().unwrap();
            if args == ["mcp"] {
                self.identify_mcp(child.pid(), &mut stdin)?;
            }
            drop(stdin);
            loop {
                ensure!(!cancelled(), "cancelled");
                ensure!(!child.timed_out(), "child timed out");
                if let Some(status) = child.wait_timeout(Duration::from_millis(20))? {
                    return Ok(status);
                }
            }
        })();
        // The handle keeps the leader unreaped. Finish its entire group before the
        // verifier exits, even if a helper ignored TERM or the leader exited first.
        kill_process_tree(child.pid());
        child
            .wait_timeout(Duration::from_secs(2))?
            .context("could not stop child")?;
        ensure!(!cancelled(), "cancelled");
        ensure!(
            !child.timed_out(),
            "{} {} was still running after {}s",
            self.image.display(),
            args.first().unwrap_or(&"desktop"),
            self.timeout.as_secs_f64()
        );
        Ok(ChildOutput {
            status: outcome?,
            stdout: stdout.recv_timeout(Duration::from_secs(1))??,
            stderr: stderr.recv_timeout(Duration::from_secs(1))??,
            output_incomplete: false,
        })
    }

    fn identify_mcp(&self, pid: u32, stdin: &mut impl Write) -> Result<()> {
        // MCP is still waiting for initialization. Confirm which executable is answering.
        let ps = ChildCommand::new("/bin/ps")
            .args(["-ww", "-p", &pid.to_string(), "-o", "comm="])
            .timeout(Duration::from_secs(5).min(self.timeout))
            .grace(Duration::ZERO)
            .run_cancellable(&cancelled)?;
        ensure!(
            ps.success() && Path::new(ps.stdout_text().trim()).canonicalize()? == self.image,
            "launched the wrong MCP executable"
        );
        stdin.write_all(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
"#)?;
        Ok(())
    }

    pub fn relay(&self) -> Result<()> {
        let socket = self.home.join("missing.sock");
        let socket = socket.to_str().context("invalid socket path")?;
        let result = self.run(&["--bruk-mcp-relay", socket])?;
        let expected = format!("bruk-mcp-relay: couldn't reach Bruk at {socket}:");
        ensure!(
            result.status.code() == Some(1)
                && result
                    .stderr_text()
                    .lines()
                    .any(|line| line.starts_with(&expected)),
            "--bruk-mcp-relay exited with {} without saying \"{expected}\": it isn't the relay\n{}",
            result
                .status
                .code()
                .map_or_else(|| result.status.to_string(), |code| code.to_string()),
            result.stderr_text()
        );
        Ok(())
    }

    fn helpers(&self, version: &str) -> Result<()> {
        let notices = self.run(&["license"])?;
        ensure!(
            notices.success() && notices.stdout_text().contains("Atkinson Hyperlegible"),
            "license helper failed"
        );
        self.relay()?;
        let mcp = self.run(&["mcp"])?;
        ensure!(mcp.success(), "MCP helper failed: {}", mcp.stderr_text());
        check_mcp_identity(&mcp.stdout, version)
    }

    fn rejects(&self, args: &[&str], diagnostic: &str) -> Result<()> {
        let result = self.run(args)?;
        ensure!(
            result.status.code() == Some(1) && result.stderr_text().contains(diagnostic),
            "expected {diagnostic} for {args:?}, got {}: {}",
            result.status,
            result.stderr_text()
        );
        Ok(())
    }

    fn release_flags(&self) -> Result<()> {
        let token = "a".repeat(32);
        for (args, diagnostic) in [
            (
                ["--dev-profile", "Smoke"],
                "Only Bruk Dev accepts --dev-profile.",
            ),
            (
                ["--self-host", token.as_str()],
                "Use --dev-profile <name> once, with a single profile name.",
            ),
        ] {
            let result = self.run(&args)?;
            let expected = format!("{} could not start. {diagnostic}", Channel::Release.name());
            ensure!(
                result.status.code() == Some(1)
                    && result.stderr_text().lines().any(|line| line == expected),
                "expected Release to reject {}, got {}: {}",
                args[0],
                result.status,
                result.stderr_text()
            );
        }
        Ok(())
    }

    pub fn startup(&self, channel: &str, version: &str) -> Result<()> {
        factory_bundle::verify_image(channel, &self.image)?;
        let dev = self
            .home
            .join("Library/Application Support")
            .join(Channel::Dev.name());
        let data = self.home.join("Data");
        self.helpers(version)?;
        ensure!(
            !data.try_exists()? && !dev.try_exists()?,
            "helper opened a missing profile"
        );
        with_lock(&data, || {
            self.helpers(version)?;
            if channel == "release" {
                self.release_flags()?;
                self.rejects(&[], "owns this folder")?;
            }
            ensure!(!dev.try_exists()?, "unexpected Dev profile");
            Ok(())
        })?;
        if channel == "dev" {
            with_lock(&dev.join("Profiles/Smoke Tests"), || {
                self.rejects(&["--dev-profile", "Smoke Tests"], "owns this folder")
            })?;
        }
        Ok(())
    }
}

fn check_mcp_identity(bytes: &[u8], version: &str) -> Result<()> {
    let response: Value = serde_json::from_slice(bytes)?;
    let info = &response["result"]["serverInfo"];
    ensure!(info["name"] == "bruk-help", "unexpected MCP server name");
    ensure!(info["version"] == version, "unexpected MCP server version");
    Ok(())
}

fn with_lock(dir: &Path, check: impl FnOnce() -> Result<()>) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(".bruk-lock");
    let lock = File::create_new(&path)?;
    lock.try_lock()?;
    check()?;
    let entries = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    ensure!(entries == [path], "application touched an occupied profile");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn requires_the_expected_help_server_and_version() {
        let correct = br#"{"result":{"serverInfo":{"name":"bruk-help","version":"1.2.3"}}}"#;
        let other = br#"{"result":{"serverInfo":{"name":"other","version":"1.2.3"}}}"#;
        check_mcp_identity(correct, "1.2.3").unwrap();
        assert!(check_mcp_identity(correct, "2.0.0").is_err());
        assert!(check_mcp_identity(other, "1.2.3").is_err());
    }

    #[test]
    fn a_locked_profile_cannot_mask_an_ignored_self_host_flag() {
        let temp = tempfile::tempdir().unwrap();
        let image = temp.path().join("fixture");
        fs::write(
            &image,
            r#"#!/bin/sh
case "$1" in
  --dev-profile) echo "Bruk could not start. Only Bruk Dev accepts --dev-profile." >&2 ;;
  *) echo "Bruk could not start. Another Bruk window owns this folder." >&2 ;;
esac
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let probe = Probe::new(&image, Duration::from_secs(5)).unwrap();
        let error = probe.release_flags().unwrap_err();
        assert!(error.to_string().contains("reject --self-host"), "{error}");
    }
}
