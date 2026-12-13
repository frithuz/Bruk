//! The platform half: process groups and signals on Unix, `taskkill` elsewhere.

use std::process::Command;

/// The two signals the helper sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signal {
    /// `SIGTERM`: asks the process to exit.
    Terminate,
    /// `SIGKILL`: ends it.
    Kill,
}

#[cfg(unix)]
pub(super) use unix::*;

#[cfg(not(unix))]
pub(super) use other::*;

#[cfg(unix)]
mod unix {
    use std::{
        io,
        os::unix::process::{CommandExt, ExitStatusExt},
        process::ExitStatus,
    };

    use super::{Command, Signal};

    pub(in super::super) fn inherit_lease(
        command: &mut Command,
        lease: std::sync::Arc<std::fs::File>,
    ) {
        use std::os::fd::AsRawFd;
        // SAFETY: fcntl is async-signal-safe. The command owns a reference
        // to the open file for its entire lifetime. Changing FD_CLOEXEC in
        // the child leaves every other concurrent process launch alone.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(lease.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// Starts the child in a process group of its own, whose id is the child's pid. With
    /// `new_session` it gets a new session instead, which also gives it a group of its own and
    /// leaves it without a controlling terminal.
    pub(in super::super) fn isolate(command: &mut Command, new_session: bool) {
        if new_session {
            // SAFETY: the hook runs between `fork` and `exec`, where only async-signal-safe calls
            // are allowed. `setsid` is one, and the hook does nothing else.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        } else {
            command.process_group(0);
        }
    }

    /// Sends `signal` to the process group `pid` leads, or to `pid` alone when it leads none.
    pub(in super::super) fn signal_tree(pid: u32, signal: Signal) {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return;
        };
        // 0 and 1 would address our own group and init; Bruk's own pid isn't a child's.
        if pid <= 1 || pid.unsigned_abs() == std::process::id() {
            return;
        }
        let signal = match signal {
            Signal::Terminate => libc::SIGTERM,
            Signal::Kill => libc::SIGKILL,
        };
        // SAFETY: these calls take no pointers.
        unsafe {
            // Our own group's id is the pid of whatever leads it (a shell, `cargo`), never a child's.
            if pid == libc::getpgrp() {
                return;
            }
            if libc::killpg(pid, signal) != 0 {
                libc::kill(pid, signal);
            }
        }
    }

    /// Blocks until the child `pid` exits, but leaves it unreaped. Until something reaps it, the
    /// pid, and the process group it leads, can't be given to another process, so signalling
    /// them can't reach a stranger.
    pub(in super::super) fn wait_for_exit_unreaped(pid: u32) -> io::Result<ExitStatus> {
        let id: libc::id_t = pid;
        loop {
            // SAFETY: `siginfo_t` is plain data, so all zeroes is a valid value.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: `info` is a valid `siginfo_t` for `waitid` to fill in.
            let rc =
                unsafe { libc::waitid(libc::P_PID, id, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if rc == 0 {
                return Ok(exit_status(&info));
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    /// Rebuilds the `waitpid` status word that `ExitStatus` wraps from what `waitid` reported.
    fn exit_status(info: &libc::siginfo_t) -> ExitStatus {
        // SAFETY: `waitid` filled `info` in for an exited child, so `si_status` is set.
        let status = unsafe { info.si_status() };
        match info.si_code {
            libc::CLD_EXITED => ExitStatus::from_raw((status & 0xff) << 8),
            libc::CLD_DUMPED => ExitStatus::from_raw((status & 0x7f) | 0x80),
            _ => ExitStatus::from_raw(status & 0x7f),
        }
    }
}

#[cfg(not(unix))]
mod other {
    use std::process::Stdio;

    use super::{Command, Signal};

    pub(in super::super) fn isolate(_command: &mut Command, _new_session: bool) {}

    /// Ends `pid` and the processes it started (`/T`), forcibly (`/F`) for [`Signal::Kill`].
    pub(in super::super) fn signal_tree(pid: u32, signal: Signal) {
        let pid = pid.to_string();
        let mut args = vec!["/PID", pid.as_str(), "/T"];
        if signal == Signal::Kill {
            args.push("/F");
        }
        let _ = Command::new("taskkill")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
