//! Read-only database lookup for contributors. Never starts Bruk or opens a database.
use factory_config::profile::{existing_dev_database, existing_release_database};

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let path = match args.as_slice() {
        [flag] if flag == "--release" => existing_release_database(),
        [flag, name] if flag == "--dev-profile" => existing_dev_database(name, false),
        [flag, id] if flag == "--dev-session" => existing_dev_database(id, true),
        _ => {
            eprintln!("Usage: pnpm db:path --release | --dev-profile <name> | --dev-session <id>");
            return std::process::ExitCode::FAILURE;
        }
    };
    match path {
        Ok(path) => {
            println!("{}", path.display());
            std::process::ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::ExitCode::FAILURE
        }
    }
}
