//! A disposable path-style S3 service and a second, independent SigV4
//! client for tests. Neither process inherits credentials or proxy settings.
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;

pub struct RustFs {
    server: Child,
    _root: TempDir,
    pub endpoint: String,
    pub credential: String,
}

impl Drop for RustFs {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        // TempDir drops after the process releases the volume.
    }
}

impl RustFs {
    pub fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("volume");
        fs::create_dir(&data).unwrap();
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let access = format!("test{}", &Uuid::new_v4().simple().to_string()[..12]);
        let secret = Uuid::new_v4().simple().to_string();
        let binary = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../node_modules/.bin/rustfs");
        let server = Command::new(binary)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path())
            .env("RUSTFS_ACCESS_KEY", &access)
            .env("RUSTFS_SECRET_KEY", &secret)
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
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Cannot start workspace RustFS. Run pnpm install --frozen-lockfile first.");
        let mut service = Self {
            server,
            _root: root,
            endpoint: format!("http://{address}"),
            credential: format!("{access}:{secret}"),
        };
        let start = Instant::now();
        loop {
            if let Some(status) = service.server.try_wait().unwrap() {
                panic!(
                    "RustFS exited before readiness ({status}). Check the workspace binary and temporary volume."
                );
            }
            if curl()
                .args([
                    "--max-time",
                    "1",
                    &format!("{}/health/ready", service.endpoint),
                ])
                .output()
                .expect("curl is required for the RustFS fixture")
                .status
                .success()
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "RustFS did not become ready at {address} in 30 seconds"
            );
            #[expect(
                clippy::disallowed_methods,
                reason = "RustFS exposes readiness only by polling its HTTP endpoint"
            )]
            thread::sleep(Duration::from_millis(100));
        }
        service.request("PUT", "");
        service
    }

    pub fn get(&self, key: &str) -> Vec<u8> {
        self.request("GET", key)
    }

    fn request(&self, method: &str, key: &str) -> Vec<u8> {
        let mut command = curl();
        command.args([
            "--aws-sigv4",
            "aws:amz:us-east-1:s3",
            "--config",
            "-",
            "--request",
            method,
        ]);
        let mut child = command
            .arg(format!("{}/test-archive{key}", self.endpoint))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "user = \"{}\"",
            self.credential
        )
        .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "RustFS {method} failed. Check curl SigV4 support. {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    }
}

fn curl() -> Command {
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.env_clear().args([
        "--disable",
        "--silent",
        "--show-error",
        "--fail",
        "--max-time",
        "15",
    ]);
    cmd
}
