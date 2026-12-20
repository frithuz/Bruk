//! A disposable path-style S3 service and a second, independent SigV4
//! client for tests. Neither process inherits credentials or proxy settings.
use std::{
    fs, io,
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::Path,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use factory_types::{ChildCommand, PipedChild, kill_process_tree};
use tempfile::TempDir;
use uuid::Uuid;

use crate::interrupt;

pub struct RustFs {
    server: PipedChild,
    drains: Vec<JoinHandle<()>>,
    _root: TempDir,
    pub address: SocketAddr,
    pub endpoint: String,
    pub credential: String,
}

impl Drop for RustFs {
    fn drop(&mut self) {
        kill_process_tree(self.server.pid());
        let _ = self.server.wait_timeout(Duration::from_secs(2));
        for drain in self.drains.drain(..) {
            let _ = drain.join();
        }
        // TempDir drops after the process releases the volume.
    }
}

impl RustFs {
    pub fn start() -> Self {
        let access = format!("test{}", &Uuid::new_v4().simple().to_string()[..12]);
        Self::launch(&access, &Uuid::new_v4().simple().to_string()).unwrap()
    }

    /// The Dev app supplies this fixed access ID with a fresh secret per case.
    pub fn for_archive(secret: &str) -> Result<Self> {
        ensure!(
            secret.len() == 32 && secret.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid test secret"
        );
        Self::launch("testarchive", secret)
    }

    fn launch(access: &str, secret: &str) -> Result<Self> {
        let root = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let data = root.path().join("volume");
        fs::create_dir(&data)?;
        let address = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../node_modules/.bin/rustfs");
        let mut server = ChildCommand::new(binary)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path())
            .env("RUSTFS_ACCESS_KEY", access)
            .env("RUSTFS_SECRET_KEY", secret)
            .env("RUSTFS_CONSOLE_ENABLE", "false")
            .current_dir(root.path())
            .args([
                "server",
                "--address",
                &address.to_string(),
                "--region",
                "us-east-1",
            ])
            .arg(data)
            .new_session()
            .timeout(Duration::from_secs(180))
            .grace(Duration::ZERO)
            .spawn_piped()
            .context("cannot start workspace RustFS, run pnpm install --frozen-lockfile")?;
        drop(server.stdin.take());
        let mut out = server.stdout.take().unwrap();
        let mut err = server.stderr.take().unwrap();
        let drains = vec![
            thread::spawn(move || {
                let _ = io::copy(&mut out, &mut io::sink());
            }),
            thread::spawn(move || {
                let _ = io::copy(&mut err, &mut io::sink());
            }),
        ];
        let service = Self {
            server,
            drains,
            _root: root,
            address,
            endpoint: format!("http://{address}"),
            credential: format!("{access}:{secret}"),
        };
        let start = Instant::now();
        loop {
            ensure!(!interrupt::cancelled(), "RustFS cancelled");
            ensure!(
                service.server.try_wait()?.is_none(),
                "RustFS exited before readiness"
            );
            let result = curl()
                .args([
                    "--max-time",
                    "1",
                    &format!("{}/health/ready", service.endpoint),
                ])
                .run_cancellable(&interrupt::cancelled)
                .context("curl is required for the RustFS fixture")?;
            if result.success() {
                break;
            }
            ensure!(
                start.elapsed() < Duration::from_secs(30),
                "RustFS did not become ready in 30 seconds"
            );
            thread::park_timeout(Duration::from_millis(100));
        }
        service.request("PUT", "")?;
        Ok(service)
    }

    pub fn get(&self, key: &str) -> Vec<u8> {
        self.request("GET", key).unwrap()
    }

    pub fn try_get(&self, key: &str) -> Result<Vec<u8>> {
        self.request("GET", key)
    }

    fn request(&self, method: &str, key: &str) -> Result<Vec<u8>> {
        let output = curl()
            .args([
                "--aws-sigv4",
                "aws:amz:us-east-1:s3",
                "--config",
                "-",
                "--request",
                method,
            ])
            .arg(format!("{}/test-archive{key}", self.endpoint))
            .stdin_bytes(format!("user = \"{}\"\n", self.credential))
            .run_cancellable(&interrupt::cancelled)?;
        ensure!(
            output.success() && !output.output_incomplete,
            "RustFS {method} failed, check curl SigV4 support"
        );
        Ok(output.stdout)
    }
}

fn curl() -> ChildCommand {
    ChildCommand::new("/usr/bin/curl")
        .env_clear()
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--max-time",
            "15",
            "--globoff",
            "--max-filesize",
            "8388608",
        ])
        .timeout(Duration::from_secs(17))
}

#[test]
#[ignore = "requires the installed native RustFS fixture and curl SigV4"]
fn failed_download_releases_temporary_storage_and_bound_port() {
    let (address, path) = {
        let service = RustFs::for_archive(&Uuid::new_v4().simple().to_string()).unwrap();
        let path = service._root.path().to_owned();
        assert!(path.join("volume").is_dir());
        assert!(service.try_get("/missing").is_err());
        (service.address, path)
    };
    assert!(!path.exists());
    assert!(std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err());
}
