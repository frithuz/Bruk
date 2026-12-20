//! Optional live comparison. Builders stay in the exporter crate, while the
//! disposable project client and the packaged desktop stay on the host side.
mod client;
mod observations;
#[path = "../../../../factory-module-langfuse/tests/support/mod.rs"]
mod synthetic;

use anyhow::{Context, Result, ensure};
use client::Client;
use serde_json::Value;
use std::time::Duration;
use synthetic::{batches, exporter, replay};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Replay,
    Module,
    Chat,
    Managed,
    Routes,
}

fn split(mut body: Value, mode: Mode) -> Result<Vec<Value>> {
    let rows = body["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array_mut()
        .context("missing fixture spans")?;
    let (late, early): (Vec<_>, Vec<_>) = std::mem::take(rows).into_iter().partition(|s| {
        if mode == Mode::Managed {
            s["name"] == "model.title"
        } else {
            s.get("parentSpanId").is_none()
        }
    });
    ensure!(
        !early.is_empty() && !late.is_empty(),
        "missing delayed observations"
    );
    let mut delayed = body.clone();
    body["resourceSpans"][0]["scopeSpans"][0]["spans"] = Value::Array(early);
    delayed["resourceSpans"][0]["scopeSpans"][0]["spans"] = Value::Array(late);
    Ok(vec![body, delayed])
}

fn series(mode: Mode, approved: Vec<Value>) -> Result<Vec<Value>> {
    let start = factory_types::system_time_now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as u64
        - 60_000_000_000;
    match mode {
        Mode::Replay => Ok(replay::batches(start)),
        Mode::Chat => split(exporter::payload(&batches::chat_sample(start)), mode),
        Mode::Module => split(exporter::payload(&batches::sample(start)), mode),
        Mode::Managed => split(exporter::payload(&batches::managed(start)), mode),
        Mode::Routes => {
            ensure!(!approved.is_empty(), "no approved viewer observations");
            Ok(approved)
        }
    }
}

pub fn check(
    mode: Mode,
    approved: Vec<Value>,
    port: u16,
    secret: &str,
    timeout: Duration,
    interval: Duration,
) -> Result<Vec<Value>> {
    let client = Client::connect(port, secret, timeout, interval)?;
    let mut reports = vec![];
    let mut pending = Some(approved);
    let modes = if mode == Mode::Routes {
        &[Mode::Routes, Mode::Managed][..]
    } else {
        std::slice::from_ref(&mode)
    };
    for &case in modes {
        let bodies = series(case, pending.take().unwrap_or_default())?;
        for (index, body) in bodies.iter().enumerate() {
            match (case, index) {
                (Mode::Replay, 1 | 4 | 5) => client.wait(3)?,
                (Mode::Module | Mode::Chat | Mode::Managed, 1) => client.wait(2)?,
                _ => {}
            }
            client.post(body)?;
        }
        reports.push(observations::verify(&client, port, case, &bodies)?);
    }
    Ok(reports)
}
