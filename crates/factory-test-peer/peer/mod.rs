//! Line-framed JSON-RPC on the installed test peer's real stdio streams.
mod mcp;
mod native;
mod notes;

use std::{
    fs,
    io::{self, BufRead, Read, Write},
    path::Path,
};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use super::Peer;

pub fn run(mode: Peer) -> Result<()> {
    let mut rpc = Rpc {
        input: io::stdin().lock(),
        output: io::stdout().lock(),
    };
    match mode {
        Peer::McpDiscovery => mcp::discovery(&mut rpc),
        Peer::McpTracker => mcp::tracker(&mut rpc),
        Peer::Notes | Peer::Approval => notes::run(&mut rpc, mode),
        Peer::Lifecycle => native::lifecycle(&mut rpc),
        Peer::Export => native::export(&mut rpc),
        Peer::Handshake
        | Peer::EarlySettings
        | Peer::ErrorHello
        | Peer::MalformedHello
        | Peer::SilentHello
        | Peer::SilentShutdown
        | Peer::HungCall
        | Peer::CancelCall => native::handshake(&mut rpc, mode),
    }
}

fn read_json(path: impl AsRef<Path>) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn append(path: impl AsRef<Path>, line: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(format!("{line}\n").as_bytes())?;
    Ok(())
}

struct Rpc {
    input: io::StdinLock<'static>,
    output: io::StdoutLock<'static>,
}

impl Rpc {
    fn receive(&mut self) -> Result<Option<Value>> {
        let mut bytes = Vec::new();
        if self
            .input
            .by_ref()
            .take(8 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            return Ok(None);
        }
        ensure!(
            bytes.last() == Some(&b'\n'),
            "oversized or incomplete RPC frame"
        );
        let frame: Value = serde_json::from_slice(&bytes)?;
        ensure!(frame["jsonrpc"] == "2.0", "invalid RPC version");
        Ok(Some(frame))
    }

    fn send(&mut self, frame: Value) -> Result<()> {
        writeln!(self.output, "{frame}")?;
        self.output.flush()?;
        Ok(())
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
    }

    fn respond(&mut self, request: &Value, result: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
    }

    fn call(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.request(id, method, params)?;
        let mut reply = self
            .receive()?
            .ok_or_else(|| anyhow::anyhow!("missing {method} reply"))?;
        ensure!(
            reply["id"] == id && reply.get("result").is_some(),
            "wrong {method} reply"
        );
        Ok(reply["result"].take())
    }
}
