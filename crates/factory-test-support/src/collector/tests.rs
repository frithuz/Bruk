use super::*;
use std::{io::Write, path::PathBuf};

fn post(address: SocketAddr, signal: &str, batch: &Value) -> Result<Value> {
    let timeout = Duration::from_secs(3);
    let mut socket = TcpStream::connect_timeout(&address, timeout)?;
    socket.set_write_timeout(Some(timeout))?;
    socket.set_read_timeout(Some(timeout))?;
    let body = serde_json::to_vec(batch)?;
    write!(
        socket,
        "POST /v1/{signal} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    socket.write_all(&body)?;
    let mut reply = String::new();
    socket.read_to_string(&mut reply)?;
    ensure!(reply.starts_with("HTTP/1.1 200 "), "expected 200 response");
    Ok(serde_json::from_str(
        reply.split_once("\r\n\r\n").unwrap().1,
    )?)
}

fn logs() -> Value {
    json!({"resourceLogs":[{"scopeLogs":[{"logRecords":[
        {"timeUnixNano":"1770000000000000000","eventName":"delivery.plan_written"},
        {"timeUnixNano":"1770000000000000001","eventName":"delivery.plan_approved"}
    ]}]}]})
}

#[test]
fn partial_rejects_one_record_per_request_and_retains_both_batches() -> Result<()> {
    let collector = Collector::start(CollectorMode::Partial)?;
    let address = collector.address;
    assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
    for _ in 0..2 {
        let reply = post(address, "logs", &logs())?;
        assert_eq!(
            reply,
            json!({"partialSuccess":{"rejectedLogRecords":"1","errorMessage":"PRIVATE-REASON"}})
        );
    }
    let capture = collector.finish()?;
    assert_eq!(capture.into_batches(), [logs(), logs()]);
    assert!(TcpStream::connect_timeout(&address, POLL).is_err());
    Ok(())
}

#[test]
fn partial_does_not_acknowledge_empty_or_unexpected_batches() -> Result<()> {
    for (signal, batch) in [("traces", logs()), ("logs", json!({"resourceLogs":[]}))] {
        let collector = Collector::start(CollectorMode::Partial)?;
        assert!(post(collector.address, signal, &batch).is_err());
        assert!(collector.finish().is_err());
    }
    Ok(())
}

fn fixture(marker: &Path, action: &str) -> ChildCommand {
    ChildCommand::new("/bin/bash")
        .args([
            "-c",
            &format!(
                r#"
set -eu
trap '' TERM
sleep 60 &
printf '%s\n' "$$" "$!" "$HOME" > "$1"
printf '{{"resourceLogs":[' > logs.jsonl
{action}
"#
            ),
            "fixture",
        ])
        .arg(marker)
}

fn stopped(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    // SAFETY: signal zero observes only whether this fixture PID still exists.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "left Collector process {pid} running"
        );
        thread::park_timeout(POLL);
    }
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
}

fn cleaned(marker: &Path) {
    let text = fs::read_to_string(marker).unwrap();
    let mut lines = text.lines();
    stopped(lines.next().unwrap().parse().unwrap());
    stopped(lines.next().unwrap().parse().unwrap());
    let root = PathBuf::from(lines.next().unwrap());
    assert!(!root.exists());
}

#[test]
fn startup_failure_and_timeout_remove_descendants_and_private_storage() {
    let temp = tempfile::tempdir().unwrap();
    let marker = temp.path().join("pids");
    for (action, reason) in [
        ("exit 17", "exited unexpectedly"),
        ("wait", "startup timed out"),
    ] {
        let result = Process::start(fixture(&marker, action), Duration::from_secs(1));
        assert!(result.err().unwrap().to_string().contains(reason));
        cleaned(&marker);
        fs::remove_file(&marker).unwrap();
    }
}

#[test]
fn abort_and_stalled_flush_release_an_incomplete_capture() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let marker = temp.path().join("pids");
    for abort in [true, false] {
        let process = Process::spawn(fixture(&marker, "wait"))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !process.root.path().join("logs.jsonl").exists() {
            ensure!(Instant::now() < deadline, "fixture did not write");
            process.child.wait_timeout(POLL)?;
        }
        assert_eq!(
            fs::metadata(process.root.path())?.permissions().mode() & 0o077,
            0
        );
        if abort {
            drop(Monitor::start(process, CollectorMode::Export)?);
        } else {
            let error = process
                .flush(&CancelToken::new(), Duration::from_millis(100))
                .unwrap_err();
            assert!(error.to_string().contains("flush timed out"));
            drop(process);
        }
        cleaned(&marker);
        fs::remove_file(&marker)?;
    }
    Ok(())
}

#[test]
fn refuse_truncated_mixed_linked_and_oversized_capture_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("logs.jsonl");
    let linked = dir.path().join("linked.jsonl");
    std::os::unix::fs::symlink(&file, &linked)?;
    let mut remaining = MAX_CAPTURE;
    fs::write(&file, "{\"resourceLogs\":[")?;
    assert!(read_batches(&file, "resourceLogs", &mut remaining).is_err());
    fs::write(&file, logs().to_string())?;
    assert!(read_batches(&file, "resourceSpans", &mut remaining).is_err());
    assert!(read_batches(&linked, "resourceLogs", &mut remaining).is_err());
    assert!(read_batches(&file, "resourceLogs", &mut 8).is_err());
    Ok(())
}

#[test]
#[ignore = "requires workspace Collector Contrib"]
fn real_collector_flushes_separate_signals_and_releases_its_port() -> Result<()> {
    let collector = Collector::start(CollectorMode::Export)?;
    let address = collector.address;
    assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
    post(address, "logs", &logs())?;
    post(
        address,
        "traces",
        &json!({"resourceSpans":[{"scopeSpans":[{"spans":[{
            "name":"workflow.run","traceId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","spanId":"bbbbbbbbbbbbbbbb",
            "startTimeUnixNano":"1770000000000000001","endTimeUnixNano":"1770000000000000002"
        }]}]}]}),
    )?;
    post(
        address,
        "metrics",
        &json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[{
            "name":"bruk.operation.completed","sum":{"aggregationTemporality":1,"dataPoints":[{"asDouble":7.0}]}
        }]}]}]}),
    )?;
    let capture = collector.finish()?;
    assert!(TcpStream::connect_timeout(&address, POLL).is_err());
    assert_eq!(
        (
            capture.logs.len(),
            capture.traces.len(),
            capture.metrics.len()
        ),
        (1, 1, 1)
    );
    assert_eq!(
        capture.logs[0]["resourceLogs"][0]["scopeLogs"][0]["logRecords"][1]["timeUnixNano"],
        "1770000000000000001"
    );
    assert_eq!(
        capture.traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["name"],
        "workflow.run"
    );
    assert_eq!(capture.metrics[0]["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0]["sum"]["dataPoints"][0]["asDouble"].as_f64(), Some(7.));
    Ok(())
}

#[test]
#[ignore = "requires workspace Collector Contrib"]
fn real_first_write_interrupts_before_owner_finishes_and_removes_capture() -> Result<()> {
    let process = Process::start(pinned(), STARTUP)?;
    let pid = process.child.pid();
    let root = process.root.path().to_owned();
    let address = process.address;
    let monitor = Monitor::start(process, CollectorMode::Interrupt)?;
    post(address, "logs", &logs())?;
    let deadline = Instant::now() + FLUSH;
    while root.exists() {
        ensure!(
            Instant::now() < deadline,
            "first-write interruption stalled"
        );
        thread::park_timeout(POLL);
    }
    stopped(pid as i32);
    assert!(TcpStream::connect_timeout(&address, POLL).is_err());
    let capture = monitor.finish()?;
    assert_eq!(capture.logs.len(), 1);
    assert!(capture.traces.is_empty() && capture.metrics.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires workspace Collector Contrib"]
fn real_abort_with_an_incomplete_http_body_stops_the_group_and_removes_files() -> Result<()> {
    let process = Process::start(pinned(), STARTUP)?;
    let pid = process.child.pid();
    let address = process.address;
    let root = process.root.path().to_owned();
    let monitor = Monitor::start(process, CollectorMode::Export)?;
    let mut client = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    client.set_write_timeout(Some(Duration::from_secs(1)))?;
    write!(
        client,
        "POST /v1/logs HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{"
    )?;
    drop(monitor);
    stopped(pid as i32);
    assert!(!root.exists());
    assert!(TcpStream::connect_timeout(&address, POLL).is_err());
    Ok(())
}
