//! Fixed offline peers installed from the signed Dev bundle. The host starts
//! the approved entry point in its package directory, without arguments.
mod contributions;
mod lifecycle;

use std::{
    env, fs,
    io::{self, BufRead, Read, Write},
    process,
};

use serde_json::{Value, json};

fn main() -> process::ExitCode {
    if run().is_ok() {
        process::ExitCode::SUCCESS
    } else {
        process::ExitCode::FAILURE
    }
}

fn run() -> io::Result<()> {
    let dir = env::current_dir()?;
    if include_str!("../../../build-channel").trim() != "dev" || env::args_os().len() != 1 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (id, entrypoint) = if dir.ends_with("modules/external/fixture.parity") {
        ("fixture.parity", "peer")
    } else if dir.ends_with("modules/external/fixture.lifecycle") {
        ("fixture.lifecycle", "check")
    } else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if env::current_exe()?.canonicalize()? != dir.join(entrypoint) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut hello: Value = serde_json::from_slice(&fs::read("module.json")?)?;
    if hello["manifest"]["id"] != id || hello["entrypoint"] != entrypoint {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    hello.as_object_mut().unwrap().remove("entrypoint");
    if id == "fixture.lifecycle" {
        return lifecycle::run(hello);
    }
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("../../parity.log")?;
    let mut record = |event: &str| log.write_all(format!("{event} {}\n", process::id()).as_bytes());
    record("start")?;
    serve(hello, |method, params| {
        if method == "module.shutdown" {
            // The host may stop the group as soon as it receives this reply.
            record("stop")?;
            Ok(Some(Value::Null))
        } else {
            contributions::respond(method, params, &mut record)
        }
    })
}

fn serve(
    hello: Value,
    mut respond: impl FnMut(&str, &Value) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = String::new();
    loop {
        line.clear();
        input
            .by_ref()
            .take(8 * 1024 * 1024 + 1)
            .read_line(&mut line)?;
        if !line.ends_with('\n') {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let frame: Value = serde_json::from_str(&line)?;
        let method = frame["method"].as_str().ok_or(io::ErrorKind::InvalidData)?;
        if method == "$/cancelRequest" {
            continue;
        }
        let mut reply = json!({"jsonrpc":"2.0", "id":frame["id"]});
        let result = match method {
            "module.hello" => Some(hello.clone()),
            _ => respond(method, &frame["params"])?,
        };
        if let Some(result) = result {
            reply["result"] = result;
        } else {
            reply["error"] = json!({"code":-32601, "message":"Method unavailable"});
        }
        writeln!(output, "{reply}")?;
        output.flush()?;
        if method == "module.shutdown" {
            return Ok(());
        }
    }
}
