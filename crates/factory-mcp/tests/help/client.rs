use std::{
    cell::Cell,
    env,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::ExitStatus,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

use factory_types::{ChildCommand, ChildOutput, PipedChild, kill_process_tree};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{rows, text};

const TIMEOUT: Duration = Duration::from_secs(10);

fn drain(mut pipe: impl Read + Send + 'static) -> Receiver<std::io::Result<Vec<u8>>> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = send.send(pipe.read_to_end(&mut bytes).map(|_| bytes));
    });
    receive
}

fn finish(child: &PipedChild) -> ExitStatus {
    // Wait for the leader, then kill its group while its pid is still reserved.
    // A forked process may still hold an output pipe even on a successful exit.
    let status = child.wait_timeout(TIMEOUT);
    kill_process_tree(child.pid());
    if !matches!(status, Ok(Some(_))) {
        let _ = child.wait_timeout(TIMEOUT);
    }
    assert!(!child.timed_out(), "child timed out");
    status.unwrap().expect("child failed to exit")
}

pub fn run(command: ChildCommand, input: Vec<u8>) -> ChildOutput {
    let mut child = command
        .new_session()
        .timeout(TIMEOUT)
        .grace(Duration::ZERO)
        .spawn_piped()
        .unwrap();
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let mut stdin = child.stdin.take().unwrap();
    thread::spawn(move || {
        // A command-line error may close the pipe before reading its input.
        let _ = stdin.write_all(&input);
    });
    ChildOutput {
        status: finish(&child),
        stdout: stdout.recv_timeout(TIMEOUT).unwrap().unwrap(),
        stderr: stderr.recv_timeout(TIMEOUT).unwrap().unwrap(),
        output_incomplete: false,
    }
}

pub struct Sandbox {
    pub root: PathBuf,
    _temp: TempDir,
}

impl Sandbox {
    pub fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("Bruk help ")
            .tempdir()
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(!root.starts_with(super::repo().canonicalize().unwrap()));
        Self { root, _temp: temp }
    }

    pub fn command(&self) -> ChildCommand {
        let mut cmd =
            ChildCommand::new(env::var_os("BRUK_MCP_EXE").expect("run scripts/check-mcp.sh"))
                .env_clear()
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("HOME", &self.root)
                .env("CFFIXED_USER_HOME", &self.root)
                .env("BRUK_HOME", self.root.join("home"))
                .current_dir(&self.root)
                .new_session()
                .timeout(TIMEOUT)
                .grace(Duration::ZERO);
        // scripts/check-packaged-manual.sh supplies a sandbox-exec wrapper.
        for name in ["BRUK_TEST_EXE", "BRUK_TEST_PROFILE", "BRUK_TEST_ROOT"] {
            if let Some(value) = env::var_os(name) {
                cmd = cmd.env(name, value);
            }
        }
        cmd
    }

    pub fn connect(&self, flags: &[&str]) -> Client<'_> {
        let missing_home = !self.root.join("home").exists();
        let mut child = self
            .command()
            .arg("mcp")
            .args(flags.iter().copied())
            .timeout(Duration::from_secs(90))
            .spawn_piped()
            .unwrap();
        // A large malformed request or a server that never reads must not block
        // the test driver's deadline. Drain both output pipes independently.
        let mut stdin = child.stdin.take().unwrap();
        let (send, requests) = mpsc::channel::<Vec<u8>>();
        thread::spawn(move || {
            for bytes in requests {
                if stdin.write_all(&bytes).is_err() {
                    break;
                }
            }
        });
        let output = BufReader::new(child.stdout.take().unwrap());
        let (lines, replies) = mpsc::sync_channel(8);
        thread::spawn(move || {
            for line in output.lines() {
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = drain(child.stderr.take().unwrap().take(64 * 1024));
        let mut client = Client {
            env: self,
            missing_home,
            child,
            send: Some(send),
            replies,
            stderr,
            serial: Cell::new(0),
            info: Value::Null,
            tools: Vec::new(),
        };
        client.info = client.request("initialize", json!({
            "protocolVersion":"2025-11-25", "capabilities":{}, "clientInfo":{"name":"test","version":"1"}
        }));
        assert_eq!(
            client.info["serverInfo"],
            json!({"name":"bruk-help","version":version()})
        );
        client.notify("notifications/initialized", json!({}));
        client.tools = rows(&client.request("tools/list", json!({}))["tools"]).to_vec();
        client
    }
}

pub fn version() -> String {
    env::var("BRUK_MCP_VERSION").expect("run scripts/check-mcp.sh")
}

pub struct Client<'a> {
    env: &'a Sandbox,
    missing_home: bool,
    child: PipedChild,
    send: Option<Sender<Vec<u8>>>,
    replies: Receiver<std::io::Result<String>>,
    stderr: Receiver<std::io::Result<Vec<u8>>>,
    serial: Cell<u64>,
    pub info: Value,
    pub tools: Vec<Value>,
}

impl Client<'_> {
    pub fn send(&self, bytes: Vec<u8>) {
        self.send
            .as_ref()
            .unwrap()
            .send(bytes)
            .expect("MCP stdin closed");
    }

    fn write(&self, message: Value) {
        let mut bytes = serde_json::to_vec(&message).unwrap();
        bytes.push(b'\n');
        self.send(bytes);
    }

    pub fn notify(&self, method: &str, params: Value) {
        self.write(json!({"jsonrpc":"2.0","method":method,"params":params}));
    }

    pub fn response(&self, method: &str, params: Value) -> Value {
        let id = self.serial.get() + 1;
        self.serial.set(id);
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let line = self
            .replies
            .recv_timeout(TIMEOUT)
            .unwrap_or_else(|e| {
                panic!(
                    "{method} #{id} ({}): {e:?}, stderr: {:?}",
                    params["name"],
                    self.stderr.try_recv()
                )
            })
            .unwrap();
        let result: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("invalid reply to {method} #{id}: {e}: {line}"));
        assert_eq!(result["jsonrpc"], "2.0", "{result}");
        assert_eq!(result["id"], id, "{method}: {result}");
        result
    }

    pub fn request(&self, method: &str, params: Value) -> Value {
        let mut result = self.response(method, params);
        assert!(
            result.get("result").is_some() && result.get("error").is_none(),
            "{method}: {result}"
        );
        result["result"].take()
    }

    pub fn call(&self, name: &str, arguments: Value) -> Value {
        let mut result = self.request("tools/call", json!({"name":name, "arguments":arguments}));
        assert!(
            result["isError"] != true && result.get("structuredContent").is_some(),
            "{name}: {result}"
        );
        result["structuredContent"].take()
    }

    pub fn rejects(&self, name: &str, arguments: Value) {
        let result = self.response("tools/call", json!({"name":name, "arguments":arguments}));
        assert!(
            result.get("error").is_some() || result["result"]["isError"] == true,
            "{name}: {result}"
        );
    }

    pub fn chart(&self, name: &str) -> String {
        let id = format!("manual/workflows/statecharts/{name}");
        text(&self.call("get_example", json!({"id":id}))["yaml"]).to_owned()
    }
}

impl Drop for Client<'_> {
    fn drop(&mut self) {
        drop(self.send.take());
        // The child handle holds the process group leader unreaped. Close the
        // entire group even on assertion failure or if a descendant holds a pipe.
        if thread::panicking() {
            kill_process_tree(self.child.pid());
            let _ = self.child.wait_timeout(TIMEOUT);
            return;
        }
        let status = finish(&self.child);
        let stderr = self.stderr.recv_timeout(TIMEOUT).unwrap().unwrap();
        assert!(
            status.success() && stderr.is_empty(),
            "MCP shutdown: {status:?}, stderr: {}",
            String::from_utf8_lossy(&stderr)
        );
        let extra = self.replies.recv_timeout(TIMEOUT);
        assert!(
            matches!(extra, Err(RecvTimeoutError::Disconnected)),
            "unexpected MCP stdout: {extra:?}"
        );
        if self.missing_home {
            assert!(
                !self.env.root.join("home").exists(),
                "help created a profile"
            );
        }
    }
}
