//! Fixed installed versions for testing approval, crash recovery and real quit.
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{self, Child, Command},
};

use serde_json::{Value, json};

fn descendant() -> io::Result<Child> {
    // SAFETY: This single-threaded process installs the standard disposition,
    // without a callback. The descendant inherits it across exec.
    if unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    // Keep the app's supervised process group and inherited stdio. Starting
    // another ChildCommand group here would escape the quit hook under test.
    Command::new("/bin/sleep").arg("60").env_clear().spawn()
}

pub(super) fn run(mut hello: Value) -> io::Result<()> {
    let version = match hello["manifest"]["version"].as_str() {
        Some(v @ ("1" | "2" | "3" | "4" | "5" | "6")) => v.to_owned(),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let mut log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open("../../lifecycle.log")?;
    let mut record =
        |event: &str, pid| log.write_all(format!("{event} {pid} {version}\n").as_bytes());
    record("start", process::id())?;
    if version == "4" {
        // The valid manifest on disk must not excuse an incompatible peer.
        hello["protocol"]["major"] = json!(99);
    }
    let mut helper = (version == "6").then(descendant).transpose()?;
    let outage = Path::new("../../outage");
    let serve = || {
        if let Some(child) = helper.as_ref() {
            record("helper", child.id())?;
        }
        super::serve(hello, |method, _| {
            let result = match method {
                "module.init" => {
                    if version == "5" && outage.try_exists()? {
                        process::exit(17);
                    }
                    json!({"settings_pane":true})
                }
                "settings.settings_schema" => json!({"sections":[
                    {"id":"check","title":"Check","items":[
                        {"item":"action","id":format!("v{version}"),"label":"Check"}
                    ]}
                ]}),
                "settings.validate_settings" => json!([]),
                "settings.invoke_setting_action" => {
                    // Record even a replay after recovery, when the outage has ended.
                    record("effect", process::id())?;
                    if version == "5" && outage.try_exists()? {
                        process::exit(17);
                    }
                    json!("ok")
                }
                "module.shutdown" => {
                    if let Some(child) = helper.as_mut() {
                        child.wait()?;
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    Value::Null
                }
                _ => return Ok(None),
            };
            Ok(Some(result))
        })
    };
    let result = serve();
    // On early EOF or a malformed request the fixture must clean up too.
    if let Some(mut child) = helper {
        let _ = child.kill();
        child.wait()?;
    }
    result
}
