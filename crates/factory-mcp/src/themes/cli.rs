use super::{Level, Report, validate};
use factory_modules::packages::MAX_MANIFEST_BYTES;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
};

const USAGE: &str =
    "Usage: Bruk theme validate [--wcag aa|aaa] [--format=text|json] <file|directory|->
Check module.json, a manifest, a themes block or one theme. Use - for stdin.
Output defaults to --format=text. Use --format=json for a structured report.
Contrast warnings default to AA and do not invalidate the format.";

#[derive(Default)]
enum Format {
    #[default]
    Text,
    Json,
}

fn usage() -> i32 {
    eprintln!("{USAGE}");
    2
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> i32 {
    match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("validate") => {}
        Some("-h" | "--help") if args.next().is_none() => {
            println!("{USAGE}");
            return 0;
        }
        _ => return usage(),
    }
    let mut level = None;
    let mut format = None;
    let mut path = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--wcag") if level.is_none() => {
                level = Some(match args.next().as_deref().and_then(|s| s.to_str()) {
                    Some("aa" | "AA") => Level::Aa,
                    Some("aaa" | "AAA") => Level::Aaa,
                    _ => return usage(),
                });
            }
            Some("--format=text") if format.is_none() => format = Some(Format::Text),
            Some("--format=json") if format.is_none() => format = Some(Format::Json),
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return 0;
            }
            Some(s) if s.starts_with('-') && s != "-" => return usage(),
            _ if path.is_none() => path = Some(PathBuf::from(arg)),
            _ => return usage(),
        }
    }
    let Some(path) = path else { return usage() };
    let source = match read(path) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("Cannot read theme JSON: {e}");
            return 2;
        }
    };
    let report = validate(&source, level.unwrap_or_default());
    if let Err(e) = print_report(&report, format.unwrap_or_default()) {
        eprintln!("Cannot write theme report: {e}");
        return 2;
    }
    i32::from(!report.valid)
}

fn read(mut path: PathBuf) -> io::Result<Vec<u8>> {
    let reader: Box<dyn Read> = if path.as_os_str() == "-" {
        Box::new(io::stdin().lock())
    } else {
        if path.is_dir() {
            path.push("module.json");
        }
        Box::new(File::open(path)?)
    };
    let mut source = Vec::new();
    reader
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut source)?;
    Ok(source)
}

fn print_report(report: &Report, format: Format) -> io::Result<()> {
    let mut out = io::stdout().lock();
    match format {
        Format::Text => print_text(report, &mut out),
        Format::Json => {
            serde_json::to_writer(&mut out, report)?;
            writeln!(out)
        }
    }
}

fn print_text(report: &Report, out: &mut impl Write) -> io::Result<()> {
    for error in &report.errors {
        eprintln!("Error: {error}");
    }
    if report.valid {
        let level = match report.wcag {
            Level::Aa => "AA",
            Level::Aaa => "AAA",
        };
        let ids = report
            .themes
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>();
        writeln!(
            out,
            "Valid theme format: {}. WCAG {level} contrast warnings: {}.",
            ids.join(", "),
            report.warning_count
        )?;
        for w in &report.warnings {
            // A failure just below the threshold must never display as a pass.
            let ratio = (w.ratio * 100.0).floor() / 100.0;
            writeln!(
                out,
                "Warning: {}.{} {} ({}) on {} ({}) is {ratio:.2}:1, needs {}:1 (WCAG {}).",
                w.theme,
                w.appearance,
                w.foreground,
                String::from(w.foreground_color),
                w.background,
                String::from(w.background_color),
                w.minimum,
                w.criterion
            )?;
        }
        writeln!(out, "{}", report.scope)?;
    }
    Ok(())
}
