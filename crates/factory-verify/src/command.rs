use std::{env, ffi::OsString, path::PathBuf};

const USAGE: &str = "Usage: Bruk verify <folder> [--reference <reference>]
       bruk-verify <folder> [--reference <reference>]
Check an exported artifact package offline. To match an original, supply
original:<version>:sha256:<digest> from independently verified evidence.";

/// Called by both desktop entry points before opening a profile.
pub fn run_if_asked() -> Option<i32> {
    let mut args = env::args_os().skip(1);
    (args.next()? == "verify").then(|| run(args))
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    2
}

/// Both executables pass the arguments following the command name.
pub fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    let mut folder = None;
    let mut reference = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") if folder.is_none() && reference.is_none() => {
                if args.next().is_some() {
                    return usage();
                }
                println!("{USAGE}");
                return 0;
            }
            Some("--reference") if reference.is_none() => {
                let Some(value) = args.next() else {
                    return usage();
                };
                reference = Some(value);
            }
            Some(text) if text.starts_with("--reference=") && reference.is_none() => {
                reference = Some(OsString::from(&text["--reference=".len()..]));
            }
            _ if folder.is_none() && !arg.as_encoded_bytes().starts_with(b"-") => {
                folder = Some(PathBuf::from(arg));
            }
            _ => return usage(),
        }
    }
    let Some(folder) = folder else {
        return usage();
    };
    // Non-UTF-8 references are invalid, never absent.
    let expected = reference.as_ref().map(|s| s.to_str().unwrap_or_default());
    match super::verify(&folder, expected) {
        Ok(report) => {
            println!("{report}");
            0
        }
        Err(error) => {
            eprintln!("Verification failed. {error}");
            1
        }
    }
}
