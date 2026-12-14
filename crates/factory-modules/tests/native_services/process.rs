//! The test binary plays all three roles: host, SDK module and managed child.
use std::{
    env,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    ModuleSettingsHandler,
    services::{
        PipedProcess, ProcessError, ProcessExit, ProcessOutput, ProcessService, ProcessSpec,
        SettingsScope,
    },
    settings::{FieldProblem, SettingsMap, SettingsSchema},
};
use factory_module_protocol::MAX_CHUNK;
use factory_modules::{ModuleHost, ModuleHostConfig, native::NativeModule};
use serde_json::json;

use super::{WAIT, install};

pub(super) fn fake_child() {
    match env::args().nth(2).unwrap().as_str() {
        "echo" => {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes).unwrap();
            io::stdout().write_all(&bytes).unwrap();
            io::stdout().flush().unwrap();
            io::stderr().write_all(&[0, 255, 10]).unwrap();
            std::process::exit(17);
        }
        "idle" => {
            io::stdout().write_all(b"!").unwrap();
            io::stdout().flush().unwrap();
            // Never consume stdin. Even if cleanup fails, the fixture exits on its own.
            CancelToken::new().wait_timeout(Duration::from_secs(30));
        }
        _ => unreachable!(),
    }
}

pub(super) fn fake(mode: &str) -> ProcessSpec {
    ProcessSpec::new(env::current_exe().unwrap())
        .with_args(["--fake-child", mode])
        .with_timeout_secs(15)
}

pub(super) struct Probe;

impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.process"), "Process", "1")
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::Settings)
            .with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(Probe))
    }
}

impl ModuleSettingsHandler for Probe {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        exercise(ctx.process());
        Ok(SettingsSchema::new())
    }

    fn validate_settings(
        &self,
        ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        if values["action"] == "crash" {
            std::process::exit(27);
        }
        let (child, done) = blocked(ctx.process(), &CancelToken::new());
        ctx.settings().save(
            SettingsScope::Global,
            &SettingsMap::from([("pid".into(), json!(child.pid()))]),
        )?;
        if values["action"] == "drop" {
            drop(child);
            assert_unblocked(done);
        } else {
            assert_eq!(values["action"], "hold");
            // Lose the connection with wait, read and write still in progress.
            thread::spawn(move || child.wait());
        }
        Ok(vec![])
    }
}

fn exercise(process: &dyn ProcessService) {
    assert_eq!(
        process.login_shell_path().unwrap(),
        [PathBuf::from("fake-tools")]
    );
    let cancel = CancelToken::new();
    assert_eq!(
        process.run(fake("echo").with_stdin_bytes(b"hello\0".to_vec()), &cancel),
        Ok(ProcessOutput::new(
            ProcessExit::exited(17),
            "hello\0",
            "\0\u{fffd}\n"
        ))
    );

    let (send, exit) = mpsc::channel();
    let child = process
        .spawn_piped_with_exit(
            fake("echo"),
            &cancel,
            Box::new(move |pid, status| send.send((pid, status)).unwrap()),
        )
        .unwrap();
    let mut stdin = child.take_stdin().unwrap();
    let mut stdout = child.take_stdout().unwrap();
    let mut stderr = child.take_stderr().unwrap();
    assert!(child.take_stdin().is_none());
    assert!(child.take_stdout().is_none());
    assert!(child.take_stderr().is_none());
    assert_eq!(child.try_wait(), Ok(None));

    // More than two full wire chunks. The child replies only after stdin EOF.
    let bytes: Vec<_> = (0..=(MAX_CHUNK / 2) as u32)
        .flat_map(u32::to_le_bytes)
        .collect();
    stdin.write_all(&bytes).unwrap();
    drop(stdin);
    let mut echoed = vec![0; bytes.len()];
    stdout.read_exact(&mut echoed).unwrap();
    assert!(echoed == bytes);
    let mut diagnostic = Vec::new();
    stderr.read_to_end(&mut diagnostic).unwrap();
    assert_eq!(diagnostic, [0, 255, 10]);
    assert_eq!(stdout.read(&mut [0]).unwrap(), 0);
    assert_eq!(stdout.read(&mut [0]).unwrap(), 0);
    let status = ProcessExit::exited(17);
    assert_eq!(
        exit.recv_timeout(WAIT).unwrap(),
        (child.pid(), Some(status))
    );
    assert_eq!(child.wait(), Ok(status));
    assert_eq!(child.try_wait(), Ok(Some(status)));

    let cancel = CancelToken::new();
    let (child, done) = blocked(process, &cancel);
    cancel.cancel();
    assert_eq!(child.wait(), Err(ProcessError::Cancelled));
    assert_unblocked(done);
    let token = CancelToken::new();
    let child = process.spawn_piped(fake("idle"), &token).unwrap();
    child.terminate().unwrap();
    assert!(!child.wait().unwrap().success());

    let timeout = fake("idle").with_timeout_secs(1);
    let child = process.spawn_piped(timeout.clone(), &token).unwrap();
    assert!(matches!(
        process.run(timeout, &token),
        Err(ProcessError::TimedOut { after_secs: 1, .. })
    ));
    assert!(matches!(
        child.wait(),
        Err(ProcessError::TimedOut { after_secs: 1, .. })
    ));
}

fn blocked(
    process: &dyn ProcessService,
    cancel: &CancelToken,
) -> (Box<dyn PipedProcess>, mpsc::Receiver<bool>) {
    let child = process.spawn_piped(fake("idle"), cancel).unwrap();
    let mut input = child.take_stdin().unwrap();
    let mut output = child.take_stdout().unwrap();
    let (started, ready) = mpsc::channel();
    let (finished, done) = mpsc::channel();
    let reader = started.clone();
    let read = finished.clone();
    thread::spawn(move || {
        let mut buf = [0];
        output.read_exact(&mut buf).unwrap();
        assert_eq!(buf, *b"!");
        reader.send(()).unwrap();
        let _ = read.send(!matches!(output.read(&mut buf), Ok(1..)));
    });
    thread::spawn(move || {
        input.write_all(b"!").unwrap();
        started.send(()).unwrap();
        let _ = finished.send(input.write_all(&vec![0; 2 * 1024 * 1024]).is_err());
    });
    ready.recv_timeout(WAIT).unwrap();
    ready.recv_timeout(WAIT).unwrap();
    assert_eq!(
        done.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    );
    // A stalled stream must not tie up the registry or the connection.
    assert_eq!(child.try_wait(), Ok(None));
    (child, done)
}

fn assert_unblocked(done: mpsc::Receiver<bool>) {
    for _ in 0..2 {
        assert!(done.recv_timeout(WAIT).unwrap());
    }
}

fn start() -> (tempfile::TempDir, Arc<ModuleHost>, Arc<NativeModule>) {
    let root = tempfile::tempdir().unwrap();
    let config = ModuleHostConfig::new(root.path()).with_tool_path([PathBuf::from("fake-tools")]);
    let host = Arc::new(ModuleHost::start(config, vec![]));
    install(&host, root.path(), "process-peer", &Probe);
    let module = host
        .start_native(Probe.manifest().id)
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap();
    (root, host, module)
}

pub(super) fn parity() {
    let (_root, host, module) = start();
    exercise(module.context().process());
    module
        .peer()
        .call(
            "settings.settings_schema",
            json!({}),
            &CancelToken::new(),
            WAIT * 2,
        )
        .unwrap();
    host.shutdown();
}

#[cfg(unix)]
pub(super) fn cleanup() {
    thread::scope(|scope| {
        for action in ["drop", "crash", "quit"] {
            scope.spawn(move || check_cleanup(action));
        }
    });
}

#[cfg(unix)]
fn check_cleanup(action: &str) {
    use factory_module_protocol::RpcError;
    // Keep the old peer and host alive until reaping. Dropping them earlier
    // could mask a leak when the module crashes.
    let (_root, host, module) = start();
    let request = |action: &str| {
        module.peer().call(
            "settings.validate_settings",
            json!({"values": {"action": action}}),
            &CancelToken::new(),
            WAIT,
        )
    };
    request(if action == "drop" { "drop" } else { "hold" }).unwrap();
    let settings = module
        .context()
        .settings()
        .load(SettingsScope::Global)
        .unwrap();
    let pid = serde_json::from_value(settings["pid"].clone()).unwrap();
    if action != "drop" {
        assert!(alive(pid));
        if action == "crash" {
            assert_eq!(request("crash"), Err(RpcError::disconnected()));
        } else {
            let (send, stopped) = mpsc::channel();
            let shutting_down = host.clone();
            thread::spawn(move || {
                shutting_down.shutdown();
                send.send(()).unwrap();
            });
            stopped.recv_timeout(WAIT).unwrap();
        }
        assert!(module.peer().disconnected().wait_timeout(WAIT));
    }
    assert_reaped(pid, action);
    assert_eq!(module.peer().is_closed(), action != "drop");
}

#[cfg(unix)]
pub(super) fn alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .output()
        .unwrap()
        .status
        .success()
}

#[cfg(unix)]
pub(super) fn assert_reaped(pid: u32, action: &str) {
    use std::time::Instant;

    // Process groups retain their PIDs through the supervisor's kill grace.
    let deadline = Instant::now() + WAIT;
    while alive(pid) {
        assert!(
            Instant::now() < deadline,
            "managed child {pid} was not reaped after {action}"
        );
        #[allow(
            clippy::disallowed_methods,
            reason = "the OS does not signal this observer when the supervisor reaps a PID"
        )]
        thread::sleep(Duration::from_millis(20));
    }
}
