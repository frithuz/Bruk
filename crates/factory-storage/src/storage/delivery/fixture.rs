//! An administrator, a checkout, and a loopback OTLP receiver. The test
//! makes an actual HTTP request, using the production signer and transport.
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use factory_secrets::MemoryStore;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    time::Instant,
};

pub(in crate::storage) struct Receiver {
    pub(in crate::storage) url: String,
    listener: TcpListener,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in bytes {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}

pub(super) fn install(db: &ProjectDatabase, body: &Value, seed: u8) {
    let root = db.path().unwrap().parent().unwrap().join("Evidence");
    fs::create_dir_all(&root).unwrap();
    let key = SigningKey::from_bytes(&[seed; 32]);
    let body = body.to_string();
    let signature = key.sign(body.as_bytes());
    fs::write(
        root.join("trust.json"),
        json!({"org":hex(key.verifying_key().as_bytes())}).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("settings.json"),
        json!({"body":body,"signature":hex(&signature.to_bytes())}).to_string(),
    )
    .unwrap();
}

pub(super) fn policy(endpoint: &str, revision: i64) -> Value {
    json!({"schema":1,"issuer":"org","revision":revision,"expires_at":current_unix_seconds()+3600,
           "repositories":[{"host":"github.com","id":"42","aliases":["acme/test","acme/renamed"],
                             "git_identity":true,"endpoint":endpoint}]})
}

pub(super) fn git(root: &Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap()
            .status
            .success()
    );
}

pub(in crate::storage) fn enroll(db: &ProjectDatabase, checkout: &Path) -> Receiver {
    fs::create_dir_all(checkout).unwrap();
    if !checkout.join(".git").exists() {
        git(checkout, &["init", "-q"]);
    }
    git(
        checkout,
        &[
            "config",
            "--replace-all",
            "remote.origin.url",
            "https://github.com/acme/test.git",
        ],
    );
    let receiver = Receiver::new();
    install(db, &policy(&receiver.url, 1), 7);
    receiver
}

pub(super) fn credential(batch: &Batch, value: &str) -> MemoryStore {
    let store = MemoryStore::new();
    store
        .set(
            &batch.credential(),
            "Audit credential",
            &value.to_owned().into(),
        )
        .unwrap();
    store
}

impl Receiver {
    pub(in crate::storage) fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/v1/logs", listener.local_addr().unwrap());
        Self { url, listener }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "nonblocking TCP accept has no deadline, poll until a real HTTP request or timeout"
    )]
    pub(in crate::storage) fn listen(
        &self,
        token: &str,
        status: u16,
        body: &str,
    ) -> std::thread::JoinHandle<Value> {
        let listener = self.listener.try_clone().unwrap();
        let body = body.to_owned();
        let expected = token.to_owned();
        std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let start = Instant::now();
            let mut conn = loop {
                if let Ok((stream, _)) = listener.accept() {
                    break stream;
                }
                assert!(start.elapsed() < Duration::from_secs(5), "no OTLP request");
                std::thread::sleep(Duration::from_millis(2));
            };
            conn.set_nonblocking(false).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&conn);
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                headers.push(line.trim_end().to_ascii_lowercase());
            }
            assert_eq!(headers[0], "post /v1/logs http/1.1");
            assert!(headers.contains(&"content-type: application/json".into()));
            assert!(headers.contains(&format!("authorization: {}", expected.to_lowercase())));
            let n: usize = headers
                .iter()
                .find_map(|h| h.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut bytes = vec![0; n];
            reader.read_exact(&mut bytes).unwrap();
            write!(conn,"HTTP/1.1 {status} OTLP\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        })
    }

    pub(super) fn respond(
        &self,
        db: &ProjectDatabase,
        batch: &Batch,
        token: &str,
        status: u16,
        body: &str,
    ) -> (Value, Response) {
        let server = self.listen(token, status, body);
        let ack = if batch.personal_credential.is_some() {
            batch.send(db.audit_keychain.as_deref().unwrap(), || batch.allowed(db))
        } else {
            batch.send(&credential(batch, token), || batch.allowed(db))
        };
        (server.join().unwrap(), ack)
    }

    pub(in crate::storage) fn collect(&self, db: &ProjectDatabase) -> Vec<String> {
        let mut records = vec![];
        while let Some(batch) = db.claim_audit_batch().unwrap() {
            let (payload, ack) = self.respond(db, &batch, "Bearer synthetic-only", 200, "{}");
            assert!(matches!(ack, Response::Accepted));
            db.finish_audit_batch(&batch, &ack).unwrap();
            let logs = payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                .as_array()
                .unwrap();
            for log in logs {
                records.push(log["body"]["stringValue"].as_str().unwrap().to_owned());
            }
        }
        records
    }
}
