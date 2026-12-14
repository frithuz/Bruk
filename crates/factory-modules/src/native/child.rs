//! Own the module's process group independently of the protocol reader and writer.

use std::time::Duration;

use factory_module_api::{CancelToken, services::MINIMAL_ENV_VARS};
use factory_module_protocol::{Peer, RpcError, drain_stderr};
use factory_types::{ChildCommand, ChildError};
use serde_json::Value;

use crate::packages::Package;

// The module has already had its chance to respond to module.shutdown.
const KILL_GRACE: Duration = Duration::from_millis(100);
const EXIT_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct NativeChild {
    pub(super) peer: Peer,
    exited: CancelToken,
}

impl NativeChild {
    pub(super) fn spawn(
        package: &Package,
        handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Result<Value, RpcError>
        + Send
        + Sync
        + 'static,
    ) -> Result<Self, String> {
        let exited = CancelToken::new();
        let report = exited.clone();
        let mut child = ChildCommand::new(&package.executable)
            .current_dir(&package.directory)
            .new_session()
            .env_clear()
            .envs(
                MINIMAL_ENV_VARS
                    .iter()
                    .filter_map(|&name| std::env::var_os(name).map(|value| (name, value))),
            )
            .grace(KILL_GRACE)
            .spawn_piped_with_exit(move |_, _, _| report.cancel())
            .map_err(|err| match err {
                ChildError::NotFound { .. } => {
                    "Module executable or interpreter missing. Reinstall the module."
                }
                _ => {
                    "Could not start the module. Check its permissions and platform compatibility."
                }
            })?;

        let stdin = child.stdin.take().expect("spawn_piped provides stdin");
        let stdout = child.stdout.take().expect("spawn_piped provides stdout");
        let stderr = child.stderr.take().expect("spawn_piped provides stderr");
        let terminator = child.terminator();

        // The leader can exit while descendants still hold the pipes. Stop the
        // group and release the handle for reaping even if EOF never arrives.
        exited.on_cancel(move || child.terminate()).keep();

        // Never join a drainer on a potentially inherited pipe or log its contents.
        if drain_stderr(stderr).is_err() {
            terminator.terminate();
            exited.wait_timeout(EXIT_TIMEOUT);
            return Err("Could not start the module diagnostics thread. Try again.".into());
        }
        let peer = Peer::start(stdout, stdin, handler);
        // A descendant can inherit the writer. Don't rely on EOF to retire
        // the connection when the supervised process has already exited.
        let connection = peer.clone();
        exited.on_cancel(move || connection.close()).keep();
        // Conversely, EOF or an invalid frame need not mean the child has exited.
        peer.disconnected()
            .on_cancel(move || terminator.terminate())
            .keep();
        Ok(Self { peer, exited })
    }

    pub(super) fn stop(&self) {
        self.peer.close();
        self.exited.wait_timeout(EXIT_TIMEOUT);
    }
}

impl Drop for NativeChild {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;

    const LIMIT: Duration = Duration::from_secs(3);

    fn launch(script: &str) -> (tempfile::TempDir, NativeChild) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("acme.notes");
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(
            dir.join("module.json"),
            include_bytes!("../../../../protocol/1.0/examples/acme.notes/module.json"),
        )
        .unwrap();
        let executable = dir.join("bin/notes");
        fs::write(&executable, format!("#!/bin/sh\ntrap '' TERM\n{script}\n")).unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
        let package = crate::packages::inspect(&dir).unwrap();
        let child = NativeChild::spawn(&package, |_, _, _, _| Err(RpcError::unknown())).unwrap();
        (root, child)
    }

    #[test]
    fn eof_stops_a_module_that_ignores_termination() {
        let (_root, child) = launch("exec 1>&-\nexec /bin/sleep 30");
        assert!(child.peer.disconnected().wait_timeout(LIMIT));
        assert!(child.exited.wait_timeout(LIMIT));
    }

    #[test]
    fn leader_exit_stops_descendants_holding_stdout_open() {
        let (_root, child) = launch("/bin/sleep 30 &\nexit 0");
        assert!(child.exited.wait_timeout(LIMIT));
        assert!(child.peer.disconnected().wait_timeout(LIMIT));
    }
}
