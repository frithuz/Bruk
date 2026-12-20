//! A strict, sequential test host. Only the next expected callback can
//! receive a reply. No host service can perform a real operation.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::Path,
    process::{ChildStdin, ChildStdout},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use factory_module_protocol::{MAX_FRAME, MAX_ID};
use factory_test_support::interrupt;
use factory_types::{ChildCommand, kill_process_tree};
use serde_json::{Value, json};

pub struct Host {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u64,
    callback: u64,
}

impl Host {
    fn send(&mut self, frame: Value) -> Result<()> {
        writeln!(self.input, "{frame}")?;
        self.input.flush()?;
        Ok(())
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = Vec::new();
        self.output
            .by_ref()
            .take(MAX_FRAME as u64 + 1)
            .read_until(b'\n', &mut line)?;
        ensure!(
            line.ends_with(b"\n"),
            "missing, incomplete or oversized SDK frame"
        );
        let frame: Value =
            serde_json::from_slice(&line).map_err(|_| anyhow::anyhow!("invalid SDK JSON"))?;
        ensure!(frame["jsonrpc"] == "2.0", "invalid JSON-RPC version");
        Ok(frame)
    }

    pub fn begin(&mut self, method: &str, params: Value) -> Result<()> {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
    }

    pub fn reply(&mut self) -> Result<Value> {
        let mut frame = self.read()?;
        ensure!(
            frame["id"] == self.id
                && frame
                    .as_object()
                    .is_some_and(|f| f.len() == 3 && f.contains_key("result")),
            "expected successful reply to request {}",
            self.id
        );
        Ok(frame["result"].take())
    }

    pub fn refused(&mut self, code: i32) -> Result<()> {
        let frame = self.read()?;
        ensure!(
            frame["id"] == self.id
                && frame.as_object().is_some_and(|f| f.len() == 3)
                && frame["error"]["code"] == code,
            "expected SDK error {code}"
        );
        Ok(())
    }

    pub fn callback(&mut self, method: &str, params: Value, result: Value) -> Result<()> {
        let frame = self.read()?;
        let id = frame["id"].as_u64().context("missing callback ID")?;
        ensure!(id > self.callback && id <= MAX_ID, "invalid callback ID");
        ensure!(
            frame["method"] == method
                && frame["params"] == params
                && frame.as_object().is_some_and(|f| f.len() == 4),
            "unexpected callback, expected {method}"
        );
        self.callback = id;
        self.send(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

pub fn exercise(
    executable: &Path,
    timeout: Duration,
    exchange: impl FnOnce(&mut Host) -> Result<()> + Send,
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let mut process = ChildCommand::new(executable.canonicalize()?)
        .env_clear()
        .env("HOME", home.path())
        .current_dir(home.path())
        .new_session()
        .timeout(timeout)
        .grace(Duration::ZERO)
        .spawn_piped()?;
    let mut host = Host {
        input: process.stdin.take().unwrap(),
        output: BufReader::new(process.stdout.take().unwrap()),
        id: 0,
        callback: 0,
    };
    let mut logs = process.stderr.take().unwrap();
    let stop = process.terminator();
    thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let result = exchange(&mut host).and_then(|()| {
                ensure!(host.output.fill_buf()?.is_empty(), "extra SDK output");
                Ok(())
            });
            if result.is_err() {
                stop.terminate();
            }
            result
        });
        let diagnostics = scope.spawn(move || io::copy(&mut logs, &mut io::sink()));
        let status = loop {
            if interrupt::cancelled() {
                process.terminate();
            }
            match process.wait_timeout(Duration::from_millis(50)) {
                Ok(None) => continue,
                other => break other,
            }
        };
        // Keep the leader unreaped while closing any pipes held by its helpers.
        kill_process_tree(process.pid());
        let result = worker.join().expect("SDK host panicked");
        let bytes = diagnostics.join().expect("stderr drain panicked")?;
        ensure!(!interrupt::cancelled(), "SDK check cancelled");
        ensure!(!process.timed_out(), "SDK exchange timed out");
        result?;
        ensure!(
            status?.is_some_and(|s| s.success()),
            "SDK exited unsuccessfully"
        );
        ensure!(bytes == 0, "unexpected SDK diagnostics");
        Ok(())
    })
}
