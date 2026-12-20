use std::{sync::Arc, time::Duration};

use super::output::Output;
use anyhow::Result;
use factory_test_support::{Listener, Request, Response};
use serde_json::Value;

fn rows(request: &Request) -> Option<Value> {
    if request.method != "POST" || request.path != "/records" {
        return None;
    }
    let mut batch: Value = serde_json::from_slice(&request.body).ok()?;
    let rows = batch.get_mut("rows")?.take();
    let items = rows.as_array()?;
    if !(1..=64).contains(&items.len()) {
        return None;
    }
    for row in items {
        for (key, value) in row.as_object()? {
            if !matches!(
                key.as_str(),
                "trace"
                    | "span"
                    | "parent"
                    | "operation"
                    | "outcome"
                    | "measure"
                    | "unit"
                    | "amount"
                    | "kind"
            ) || value.is_object()
                || value.is_array()
            {
                return None;
            }
        }
    }
    Some(rows)
}

pub fn listen(port: u16, output: Arc<Output>) -> Result<Listener> {
    Listener::bind(
        port,
        256 * 1024,
        Duration::from_secs(5),
        move |request, stop| {
            let Some(rows) = rows(request) else {
                return Ok(Response::new(400, []));
            };
            output.line(rows, Some(stop))?;
            Ok(Response::new(204, []))
        },
    )
}
