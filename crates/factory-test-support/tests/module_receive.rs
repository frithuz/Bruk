//! Walkthroughs run in a separate process with an assigned loopback port.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::ChildStdout,
    time::{Duration, Instant},
};

use factory_types::{ChildCommand, PipedChild};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_module-receive");
const WAIT: Duration = Duration::from_secs(8);
const SECRET: &str = "PRIVATE_RECEIVER_CANARY";

struct Walkthrough {
    process: PipedChild,
    address: SocketAddr,
    output: BufReader<ChildStdout>,
}

impl Walkthrough {
    fn start(name: &str, path: &str) -> Self {
        let mut process = ChildCommand::new(BIN)
            .args([name, "--port", "0"])
            .timeout(Duration::from_secs(20))
            .spawn_piped()
            .unwrap();
        let mut output = BufReader::new(process.stdout.take().unwrap());
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let address: SocketAddr = line
            .trim_end()
            .strip_prefix("Listening at http://")
            .unwrap()
            .strip_suffix(path)
            .unwrap()
            .parse()
            .unwrap();
        assert!(address.ip().is_loopback());
        assert_ne!(address.port(), 0);
        Self {
            process,
            address,
            output,
        }
    }

    fn connect(&self, head: &str) -> TcpStream {
        let mut client = TcpStream::connect_timeout(&self.address, WAIT).unwrap();
        client.set_write_timeout(Some(WAIT)).unwrap();
        client.set_read_timeout(Some(WAIT)).unwrap();
        write!(client, "{head}\r\nAuthorization: Bearer {SECRET}\r\n\r\n").unwrap();
        client
    }

    fn post(&self, path: &str, data: &str, status: u16) {
        let mut stream = self.connect(&format!(
            "POST {path} HTTP/1.1\r\nContent-Length: {}",
            data.len()
        ));
        stream.write_all(data.as_bytes()).unwrap();
        check(stream, status);
    }

    fn rows(&mut self, expected: &Value) {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), *expected);
    }

    fn interrupt(&self) {
        // The process is supervised and remains unreaped until the handle drops.
        assert_eq!(
            unsafe { libc::kill(self.process.pid() as _, libc::SIGINT) },
            0
        );
        let status = self
            .process
            .wait_timeout(Duration::from_secs(2))
            .unwrap()
            .expect("did not interrupt pending connections");
        assert!(status.success(), "{status}");
        assert!(TcpStream::connect_timeout(&self.address, WAIT).is_err());
    }

    fn finish(mut self) {
        self.interrupt();
        let mut rest = String::new();
        self.output.read_to_string(&mut rest).unwrap();
        self.process
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut rest)
            .unwrap();
        assert_eq!(rest, "", "only approved batches can be printed");
    }
}

#[test]
fn relay_exits_even_if_the_stdout_reader_stalls() {
    let mut server = Walkthrough::start("relay", "/records");
    let data = json!({"rows":[{"operation":"x".repeat(250 * 1024)}]}).to_string();
    let mut clients = Vec::new();
    for _ in 0..6 {
        let mut client = server.connect(&format!(
            "POST /records HTTP/1.1\r\nContent-Length: {}",
            data.len()
        ));
        client.write_all(data.as_bytes()).unwrap();
        clients.push(client);
    }
    // Wait for output to start, leaving the remaining bytes unread.
    assert!(server.output.fill_buf().unwrap().starts_with(b"["));
    server.interrupt();
    let mut diagnostics = String::new();
    server
        .process
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut diagnostics)
        .unwrap();
    assert_eq!(diagnostics, "");
}

fn check(mut stream: TcpStream, status: u16) -> String {
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status} ")),
        "{response}"
    );
    assert!(!response.contains(SECRET));
    response.split_once("\r\n\r\n").unwrap().1.to_owned()
}

#[test]
fn relay_accepts_the_standalone_scenario_and_limit_values() {
    let mut server = Walkthrough::start("relay", "/records");
    let scenario: Value = serde_json::from_str(include_str!(
        "../../../examples/native-module/relay/scenario.json"
    ))
    .unwrap();
    let batch = scenario["steps"][1]["result"]["json"].as_str().unwrap();
    server.post("/records", batch, 204);
    server.rows(&serde_json::from_str::<Value>(batch).unwrap()["rows"]);

    let batch = json!({"rows":vec![json!({"parent":null, "operation":"chat.turn"});64]});
    let mut padded = batch.to_string();
    padded.extend(std::iter::repeat_n(' ', 256 * 1024 - padded.len()));
    server.post("/records", &padded, 204);
    server.rows(&batch["rows"]);
    server.finish();
}

#[test]
fn relay_rejects_malformed_or_unapproved_batches_without_logging_or_stopping() {
    let mut server = Walkthrough::start("relay", "/records");
    for body in [
        json!({}),
        json!({"rows":[]}),
        json!({"rows":"wrong"}),
        json!({"rows":[null]}),
        json!({"rows":vec![json!({});65]}),
        json!({"rows":[{"trace":"ID"},{"prompt":SECRET}]}),
        json!({"rows":[{"operation":{"prompt":SECRET}}]}),
    ] {
        server.post("/records", &body.to_string(), 400);
    }
    let accepted = json!({"rows":[{"trace":"ID"}]});
    server.post(&format!("/records?{SECRET}"), &accepted.to_string(), 400);
    server.post("/records", "", 400);
    server.post("/records", SECRET, 400);
    for head in [
        "GET /records HTTP/1.1",
        "POST /records HTTP/1.1",
        "POST /records HTTP/1.1\r\nTransfer-Encoding: chunked",
        "POST /records HTTP/1.1\r\nContent-Length: 262145",
        "POST /records HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1",
    ] {
        check(server.connect(head), 400);
    }
    server.post("/records", &accepted.to_string(), 204);
    server.rows(&accepted["rows"]);
    server.finish();
}

#[test]
fn relay_bounds_a_stalled_body_and_interrupts_another_on_exit() {
    let mut server = Walkthrough::start("relay", "/records");
    let start = Instant::now();
    let head = "POST /records HTTP/1.1\r\nContent-Length: 900";
    let stalled = server.connect(head);
    let batch = json!({"rows":[{"amount":1}]});
    server.post("/records", &batch.to_string(), 204);
    server.rows(&batch["rows"]);
    assert!(start.elapsed() < Duration::from_secs(4));
    check(stalled, 400);
    assert!((Duration::from_secs(4)..WAIT).contains(&start.elapsed()));
    let _pending = server.connect(head);
    server.post("/records", &batch.to_string(), 204);
    server.rows(&batch["rows"]);
    server.finish();
}

#[test]
fn invalid_receiver_options_fail_before_listening() {
    for args in [
        vec!["other"],
        vec!["relay", "--host", "localhost"],
        vec!["relay", "--port"],
        vec!["relay", "--port", "65536"],
        vec!["relay", "--port=1", "--port", "2"],
    ] {
        let output = ChildCommand::new(BIN)
            .args(args)
            .timeout(WAIT)
            .run()
            .unwrap();
        assert!(!output.success());
        assert!(output.stderr_text().contains("usage: pnpm module:receive"));
    }
}

const ARCHIVE: &str = "/archive/40dd267f-20a5-4447-aa39-62c33beeef0b";

#[test]
fn archive_prints_only_confirmations_and_forgets_contents_at_exit() {
    let version = "18414684-11e6-4c79-ba21-8bc14489c76c";
    let digest = hex::encode(Sha256::digest(SECRET));
    let size = SECRET.len();
    let record = |contents: bool| {
        json!({"version":1, "contents":contents, "artifact":{
            "version_id":version, "sha256":digest, "byte_count":size
        }})
        .to_string()
    };
    let send = |server: &Walkthrough, contents| {
        let payload = record(contents);
        let mut commit = server.connect(&format!(
            "POST {ARCHIVE} HTTP/1.1\r\nContent-Length: {}",
            payload.len()
        ));
        commit.write_all(payload.as_bytes()).unwrap();
        assert_eq!(check(commit, 201), digest);
    };
    let mut server = Walkthrough::start("archive", "/archive");
    server.post(ARCHIVE, &record(true), 409);
    let mut upload = server.connect(&format!(
        "PUT {ARCHIVE}/0 HTTP/1.1\r\nContent-Length: {size}"
    ));
    upload.write_all(SECRET.as_bytes()).unwrap();
    check(upload, 204);
    server.post(ARCHIVE, &record(false), 409);
    send(&server, true);
    let mut line = String::new();
    server.output.read_line(&mut line).unwrap();
    assert_eq!(line, format!("Verified file {version} {size} {digest}\n"));
    server.finish();

    let mut fresh = Walkthrough::start("archive", "/archive");
    fresh.post(ARCHIVE, &record(true), 409);
    send(&fresh, false);
    line.clear();
    fresh.output.read_line(&mut line).unwrap();
    assert_eq!(line, format!("Inventory {version} {size} {digest}\n"));
    fresh.finish();
}

#[test]
fn oversized_and_timed_out_archive_requests_leave_the_receiver_available() {
    let server = Walkthrough::start("archive", "/archive");
    for header in ["Content-Length: 65537", "Transfer-Encoding: chunked"] {
        check(
            server.connect(&format!("PUT {ARCHIVE}/0 HTTP/1.1\r\n{header}")),
            400,
        );
    }
    let head = format!("PUT {ARCHIVE}/0 HTTP/1.1\r\nContent-Length: 2");
    let start = Instant::now();
    let stalled = server.connect(&head);
    let limit = Duration::from_secs(14);
    stalled.set_read_timeout(Some(limit)).unwrap();
    check(stalled, 400);
    assert!((Duration::from_secs(9)..limit).contains(&start.elapsed()));
    let _pending = server.connect(&head);
    let mut accepted = server.connect(&head);
    accepted.write_all(b"OK").unwrap();
    check(accepted, 204);
    server.finish();
}
