//! Signal handling for foreground development commands.
use anyhow::Result;
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
};

static CANCELLED: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    CANCELLED.store(true, Ordering::Relaxed);
}

pub fn listen_for_cancellation() -> Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler has C signal ABI and only stores to a static atomic.
        let previous = unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
        if previous == libc::SIG_ERR {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn cancelled() -> bool {
    CANCELLED.load(Ordering::Relaxed)
}
