use std::{path::Path, time::Duration};

use anyhow::Result;
use factory_bundle::self_host::{self, Check};

const USAGE: &str = "Usage: pnpm test:self-host [--build] [--timeout SECONDS]
        [--feature | --artifacts | --telemetry | [--modules] [--trace-links]]

  --build        Rebuild the ad hoc signed Dev bundle first
  --feature      Exercise local feature development offline
  --artifacts    Run the offline two-slice artifact cycle
  --modules      Exercise module installation, contributions and lifecycle
  --trace-links  Verify workflow and chat trace actions offline
  --telemetry    Run the fourteen isolated loopback OTLP and SDK checks
  --timeout      Positive seconds per desktop launch through exit (default 90)";

fn parse(args: &[&str]) -> std::result::Result<(Check, bool, Duration), &'static str> {
    let mut build = false;
    let mut feature = false;
    let mut artifacts = false;
    let mut modules = false;
    let mut trace_links = false;
    let mut telemetry = false;
    let mut timeout = Duration::from_secs(90);
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--build" => build = true,
            "--feature" => feature = true,
            "--artifacts" => artifacts = true,
            "--modules" => modules = true,
            "--trace-links" => trace_links = true,
            "--telemetry" => telemetry = true,
            _ => {
                let seconds = if arg == "--timeout" {
                    args.next().ok_or("--timeout requires a value")?
                } else {
                    arg.strip_prefix("--timeout=")
                        .ok_or("unsupported self-host option")?
                };
                timeout = crate::probe::timeout(seconds)
                    .map_err(|_| "timeout must be a positive number of seconds")?;
            }
        }
    }
    let check = if feature {
        if modules || trace_links || telemetry || artifacts {
            return Err("--feature requires its own offline profile");
        }
        Check::Feature
    } else if artifacts {
        if modules || trace_links || telemetry {
            return Err("--artifacts requires its own offline profile");
        }
        Check::Artifacts
    } else if telemetry {
        if modules || trace_links {
            return Err("--telemetry requires its own profile");
        }
        Check::Telemetry
    } else {
        Check::Workflow {
            modules,
            trace_links,
        }
    };
    Ok((check, build, timeout))
}

pub fn run(root: &Path, args: &[&str]) -> Result<()> {
    if args.iter().any(|arg| matches!(*arg, "-h" | "--help")) {
        println!("{USAGE}");
        return Ok(());
    }
    let (check, build, timeout) = parse(args).unwrap_or_else(|reason| {
        eprintln!("{USAGE}\n{reason}");
        std::process::exit(2);
    });
    let result = self_host::exercise(root, check, build, timeout)
        .map_err(|error| anyhow::anyhow!("Bruk Dev self-host failed ({error})"))?;
    println!("{result}");
    Ok(())
}
