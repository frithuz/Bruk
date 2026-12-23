//! `Bruk upgrade`: updates the packaged app from Terminal, with the in-app updater's release source
//! and checks, while Bruk stays closed. It opens no profile and never starts the app.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write as _},
    mem,
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::PathBuf,
    ptr,
};

use factory_types::Channel;
use factory_updater::{AvailableUpdate, CheckOutcome};

const COMMAND: &str = "upgrade";
const USAGE: &str = "usage: Bruk upgrade\n\n\
                     Updates Bruk to the latest release without opening it. Quit Bruk first.";
const QUIT_FIRST: &str =
    "Bruk is open. Quit Bruk and run this command again, or update in the app.";

/// Runs the command if this process was started for it, giving its exit code.
pub(crate) fn run_if_asked() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next()? != COMMAND {
        return None;
    }
    let rest: Vec<_> = args.collect();
    Some(match rest.as_slice() {
        [] => match upgrade() {
            Ok(()) => 0,
            Err(err) => {
                complain(&format!("Bruk was not updated. {err}"));
                1
            }
        },
        [flag] if flag == "-h" || flag == "--help" => {
            say(USAGE);
            0
        }
        _ => {
            complain(USAGE);
            2
        }
    })
}

/// A closed pipe must not stop an update halfway, as `println!` would by panicking.
fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

fn complain(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

fn upgrade() -> Result<(), String> {
    if !factory_updater::updates_enabled() {
        return Err(factory_updater::DEV_BUILD_REASON.to_owned());
    }
    require_closed()?;
    let update = match factory_updater::check_for_update()? {
        CheckOutcome::Unavailable(reason) => return Err(reason),
        CheckOutcome::UpToDate { current_version } => {
            say(&format!("Bruk {current_version} is up to date."));
            return Ok(());
        }
        CheckOutcome::Available(update) => update,
    };
    if !update.can_install {
        return Err(why_blocked(update));
    }

    let size = update
        .size
        .map(|size| format!(" ({})", factory_updater::format_bytes(size)))
        .unwrap_or_default();
    say(&format!("Downloading Bruk {}{size}…", update.version));
    let archive = factory_updater::download_update(&update, |_, _| {})?;
    say("Installing…");
    // Somebody may have opened Bruk since the first look.
    let installed = factory_updater::install_downloaded_update_if(&archive, require_closed);
    // Nothing would use a refused archive again.
    let _ = fs::remove_file(&archive);
    let place = installed?
        .map(|bundle| format!(" at {}", bundle.display()))
        .unwrap_or_default();
    say(&format!("Bruk {} is installed{place}.", update.version));
    Ok(())
}

fn why_blocked(update: AvailableUpdate) -> String {
    let version = update.version;
    update.install_blocked_reason.unwrap_or_else(|| {
        if update.sha256.is_none() {
            format!("Bruk {version} has no checksum to verify its download with.")
        } else {
            format!("Bruk {version} cannot replace this copy of the app.")
        }
    })
}

fn require_closed() -> Result<(), String> {
    match app_is_open() {
        Ok(false) => Ok(()),
        Ok(true) => Err(QUIT_FIRST.to_owned()),
        Err(err) => Err(format!("Could not check whether Bruk is open: {err}")),
    }
}

/// Whether this copy of Bruk is running as the app. Its helpers run from the same executable, so
/// their arguments tell them apart: the app is what `startup` would start with them.
fn app_is_open() -> io::Result<bool> {
    let me = libc::pid_t::try_from(std::process::id()).map_err(io::Error::other)?;
    // Asked of the system, as for the others, so that a link or `./Bruk` compares equal.
    let exe = executable(me).ok_or_else(io::Error::last_os_error)?;
    let runs_bruk = |pid| executable(pid).as_ref() == Some(&exe);
    let mut buffer = vec![0; max_arguments()?];
    Ok(processes()?
        .into_iter()
        .filter(|&pid| pid != me && runs_bruk(pid))
        .any(|pid| match arguments(pid, &mut buffer) {
            Some(args) => {
                crate::startup::profile_name(args.get(1..).unwrap_or_default(), Channel::current())
                    .is_ok()
            }
            // It has exited, or belongs to another user: then it may be the app.
            None => runs_bruk(pid),
        }))
}

fn processes() -> io::Result<Vec<libc::pid_t>> {
    // SAFETY: with no buffer, this only counts the processes.
    let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
    let count = usize::try_from(count).map_err(|_| io::Error::last_os_error())?;
    // Room for those that start in between.
    let mut pids: Vec<libc::pid_t> = vec![0; count + 256];
    let bytes =
        libc::c_int::try_from(mem::size_of_val(pids.as_slice())).map_err(io::Error::other)?;
    // SAFETY: `pids` is writable for `bytes` bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if count <= 0 {
        return Err(io::Error::last_os_error());
    }
    pids.truncate(count.unsigned_abs() as usize);
    Ok(pids)
}

/// The executable process `pid` runs, if it's still running.
fn executable(pid: libc::pid_t) -> Option<PathBuf> {
    let mut path = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `path` is writable for the length given.
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    path.truncate(usize::try_from(len).ok().filter(|&len| len > 0)?);
    Some(OsString::from_vec(path).into())
}

/// The most room any process's arguments take.
fn max_arguments() -> io::Result<usize> {
    let mut max: libc::c_int = 0;
    let mut len = mem::size_of_val(&max);
    let mut name = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `name` has two parts, and `max` is writable for `len` bytes.
    let status = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            2,
            (&raw mut max).cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    usize::try_from(max).map_err(io::Error::other)
}

/// The arguments process `pid` was started with, its name first, if the system shows them.
fn arguments(pid: libc::pid_t, buffer: &mut [u8]) -> Option<Vec<OsString>> {
    let mut len = buffer.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `name` has three parts, and `buffer` is writable for `len` bytes.
    let status = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    // The number of arguments, the executable's path padded with zeros, then each argument.
    let (count, rest) = buffer.get(..len)?.split_first_chunk()?;
    let count = usize::try_from(libc::c_int::from_ne_bytes(*count)).ok()?;
    let rest = &rest[rest.iter().position(|&byte| byte == 0)?..];
    let rest = &rest[rest.iter().position(|&byte| byte != 0)?..];
    let args: Vec<_> = rest
        .split(|&byte| byte == 0)
        .take(count)
        .map(|arg| OsStr::from_bytes(arg).to_owned())
        .collect();
    (args.len() == count).then_some(args)
}
