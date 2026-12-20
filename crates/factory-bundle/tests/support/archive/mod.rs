mod bucket;
mod results;
mod tests;

use anyhow::{Context, Result, anyhow, ensure};
use factory_bundle::{
    process,
    self_host::{self, Mode, Snapshot},
};
use factory_module_api::{CancelToken, telemetry::valid_id};
use factory_test_support::{
    Archive, Frame, Receiver, Request, Response, RustFs, SdkBridge, package_example,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const CASES: &[&str] = &[
    "off",
    "files",
    "inventory",
    "both",
    "traces",
    "disable",
    "failure",
    "cancel",
    "change",
    "revoke",
    "restart",
];
const TIMEOUT: Duration = Duration::from_secs(75);

fn tempdir() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

pub fn exercise(root: &Path) -> Result<Value> {
    ensure!(
        root.join(".nsh/out/self-host.json").is_file(),
        "run pnpm package for a signed Dev app"
    );
    let root = root.canonicalize()?;
    let temp = tempdir()?;
    let snapshot = self_host::snapshot(&root, &temp.path().join("Private Dev.app"), false)?;
    let binary = package_example("archive", temp.path())?
        .folder
        .join("bin/archive");
    let mut report = json!({});
    for &mode in CASES {
        ensure!(!process::cancelled(), "archive cancelled");
        eprintln!("Checking archive {mode}");
        report[mode] = run_case(&snapshot, &binary, mode)
            .map_err(|e| anyhow!("archive {mode} failed ({e})"))?;
    }
    Ok(report)
}

fn pause(barrier: &TcpListener, cancel: &CancelToken) -> Result<Response> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match barrier.accept() {
            Ok((mut stream, _)) => {
                stream.set_write_timeout(Some(Duration::from_secs(1)))?;
                stream.write_all(&[1])?;
                break;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if cancel.wait_timeout(Duration::from_millis(10)) {
                    return Ok(Response::new(503, []));
                }
                ensure!(Instant::now() < deadline, "archive barrier timed out");
            }
            Err(e) => return Err(e.into()),
        }
    }
    // The application must exit independently of this acknowledgement.
    let mut response = Response::new(204, []);
    response.delay = TIMEOUT + Duration::from_secs(5);
    response.disconnect = true;
    Ok(response)
}

fn handler(
    mode: &'static str,
    archive: Arc<Mutex<Archive>>,
    barrier: TcpListener,
) -> Result<Receiver> {
    let count = Mutex::new(0);
    Receiver::listen(0, 65536, move |request, cancel| {
        let mut calls = count.lock().unwrap();
        *calls += 1;
        match (mode, *calls) {
            ("failure", 3) => return Ok(Response::new(503, [])),
            ("failure", 5) => return Ok(Response::new(403, [])),
            ("change" | "revoke", 1) | ("cancel" | "restart", 3) => return pause(&barrier, cancel),
            _ => {}
        }
        Ok(archive
            .lock()
            .unwrap()
            .accept(&request.method, &request.path, &request.body)
            .0)
    })
}

fn run_case(snapshot: &Snapshot, binary: &Path, mode: &'static str) -> Result<Value> {
    let home = tempdir()?;
    let key = Uuid::new_v4().simple().to_string();
    let bucket = matches!(mode, "both" | "traces" | "disable")
        .then(|| RustFs::for_archive(&key))
        .transpose()?;
    let barrier = TcpListener::bind("127.0.0.1:0")?;
    barrier.set_nonblocking(true)?;
    let barrier_port = barrier.local_addr()?.port();
    let delayed = if mode == "disable" {
        Some(bucket::delayed(
            bucket.as_ref().unwrap().address,
            barrier.try_clone()?,
        )?)
    } else {
        None
    };
    let bridge = SdkBridge::start(binary, home.path(), 3, Duration::from_secs(80))?;
    let archive = Arc::new(Mutex::new(Archive::default()));
    let http = handler(mode, archive.clone(), barrier)?;
    let http_port = http.address.port();
    let other = Receiver::listen(0, 8 * 1024 * 1024, |_, _| {
        Ok(Response::json(200, &json!({})))
    })?;
    let service = delayed
        .as_ref()
        .map(|s| s.address.port())
        .or_else(|| bucket.as_ref().map(|b| b.address.port()))
        .unwrap_or_else(|| other.address.port());
    let run = snapshot.launch(
        Mode::Archive {
            case: mode,
            peer: bridge.address.port(),
            http: http_port,
            service,
            barrier: barrier_port,
            logs: other.address.port(),
            key: &key,
        },
        TIMEOUT,
    )?;
    if let Some(proxy) = delayed {
        proxy.cancel();
        let traffic = proxy.into_requests().context("S3 forwarding failed")?;
        ensure!(
            traffic.len() == 2 && traffic[0].method == "GET" && traffic[1].method == "PUT",
            "unexpected delayed S3 writes"
        );
    }
    if matches!(mode, "change" | "revoke" | "cancel" | "restart") {
        http.cancel();
    }
    let frames = bridge.finish().context("SDK bridge failed")?;
    let requests = http.into_requests().context("HTTP archive failed")?;
    let traces = other
        .into_requests()
        .context("unexpected secondary delivery")?;
    let objects = bucket
        .as_ref()
        .map(bucket::download)
        .transpose()?
        .unwrap_or_default();
    ensure!(
        objects
            .values()
            .all(|bytes| clean(&key, &String::from_utf8_lossy(bytes))),
        "unexpected private data in bucket"
    );
    private(&key, &requests, &frames)?;
    telemetry(mode, &key, &traces)?;
    let receipts = results::verify(
        mode,
        &run.profile,
        http_port,
        &requests,
        &archive.lock().unwrap(),
        &frames,
        objects,
    )?;
    Ok(json!({"result":"passed","offline":2,"receipts":receipts,"logs":0}))
}

fn clean(key: &str, text: &str) -> bool {
    [
        key,
        "NOTE_CANARY",
        "CREDENTIAL_CANARY",
        "TRACE_CANARY",
        "PRIVATE-draft",
        "PRIVATE-EDIT",
    ]
    .iter()
    .all(|s| !text.contains(s))
}

fn private(key: &str, requests: &[Arc<Request>], frames: &[Arc<Frame>]) -> Result<()> {
    for r in requests {
        ensure!(
            r.headers.iter().all(|(name, value)| !name
                .to_ascii_lowercase()
                .contains("authorization")
                && clean(key, name)
                && clean(key, value))
                && clean(key, &r.path)
                && clean(key, &String::from_utf8_lossy(&r.body)),
            "unexpected private data at HTTP archive"
        );
    }
    for frame in frames {
        let message = frame.json()?;
        ensure!(
            clean(key, &String::from_utf8_lossy(&frame.bytes)) && clean(key, &message.to_string()),
            "unexpected private SDK data"
        );
        if message["method"] == "host.http.send" {
            let bytes: Vec<u8> =
                serde_json::from_value(message["params"]["request"]["body"].clone())
                    .context("unexpected SDK HTTP body")?;
            ensure!(
                clean(key, &String::from_utf8_lossy(&bytes)),
                "private SDK HTTP payload"
            );
        }
    }
    Ok(())
}

fn telemetry(mode: &str, key: &str, requests: &[Arc<Request>]) -> Result<()> {
    if mode != "traces" {
        ensure!(
            requests.is_empty(),
            "unexpected traffic at second destination"
        );
        return Ok(());
    }
    ensure!(!requests.is_empty(), "missing Langfuse traces");
    for request in requests {
        let mut authorized = false;
        for (name, value) in &request.headers {
            if name.eq_ignore_ascii_case("authorization") {
                ensure!(
                    !authorized && value == "Bearer TRACE_CANARY",
                    "wrong or repeated trace credential"
                );
                authorized = true;
            } else {
                ensure!(
                    !name.to_ascii_lowercase().contains("authorization")
                        && clean(key, name)
                        && clean(key, value),
                    "unexpected private trace header"
                );
            }
        }
        ensure!(
            request.method == "POST" && request.path == "/api/public/otel/v1/traces" && authorized,
            "unexpected trace request"
        );
        let body: Value = serde_json::from_slice(&request.body)?;
        ensure!(
            body.as_object().is_some_and(|o| o.len() == 1),
            "unexpected trace payload"
        );
        for resource in nonempty(&body, "resourceSpans")? {
            for scope in nonempty(resource, "scopeSpans")? {
                for span in nonempty(scope, "spans")? {
                    ensure!(
                        span["traceId"].as_str().is_some_and(|s| valid_id(s, 32))
                            && span["spanId"].as_str().is_some_and(|s| valid_id(s, 16))
                            && span["name"].as_str().is_some_and(|s| !s.trim().is_empty()),
                        "invalid archive trace span"
                    );
                }
            }
        }
        for text in [
            String::from_utf8_lossy(&request.body).into_owned(),
            body.to_string(),
        ] {
            ensure!(
                clean(key, &text)
                    && [
                        "PRIVATE-",
                        "Prefer underscores",
                        "Unicode spaces",
                        "No multiword rule",
                        r#""Ada""#,
                        r#""ada""#,
                        "ada-lovelace",
                        "transient",
                        r#"{\"passed\":true,\"slices\":2}"#,
                        "report.json",
                        "plan.json",
                        "/Users/",
                        "/Library/",
                        "bruk.audit",
                        "signature",
                        "bruk.checkpoint",
                        "hardware_model",
                        "serial_number",
                        "host.name",
                        "host.id",
                        "machine_id",
                        "device_id",
                        "mac_address",
                        "ORDINARY_REPLY_CONTROL"
                    ]
                    .iter()
                    .all(|s| !text.contains(s)),
                "sensitive telemetry data"
            );
        }
    }
    Ok(())
}

fn nonempty<'a>(row: &'a Value, key: &str) -> Result<&'a [Value]> {
    row[key]
        .as_array()
        .filter(|items| !items.is_empty())
        .map(Vec::as_slice)
        .with_context(|| format!("missing or empty {key}"))
}
