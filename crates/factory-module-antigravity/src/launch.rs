//! The CLI discovers repository hooks during turns, including in additional directories.
//! Its settings and the lifetime of session/new cannot isolate concurrent sessions. Apply
//! file access rules to the process and its workers instead. No repository path is interpolated
//! into the macOS sandbox profile.

use factory_module_api::{
    ModuleError,
    agent::{SandboxMode, SessionStartRequest},
    services::ProcessSpec,
};
use std::path::PathBuf;

/// Sandbox regexes match case-sensitively even on case-insensitive volumes. Our patterns
/// use lowercase literals and punctuation, so expand each letter to match either spelling.
fn deny_reads(profile: &mut String, pattern: &'static str) {
    profile.push_str("\n(deny file-read* (regex #\"");
    for c in pattern.chars() {
        if c.is_ascii_lowercase() {
            profile.extend(['[', c, c.to_ascii_uppercase(), ']']);
        } else {
            profile.push(c);
        }
    }
    profile.push_str("\"))");
}

pub(crate) fn session_process(
    mut spec: ProcessSpec,
    request: &SessionStartRequest,
) -> Result<ProcessSpec, ModuleError> {
    let mut profile = String::from("(version 1)\n(allow default)");
    // Bruk supplies the selected MCP servers over ACP. The CLI also discovers them through
    // workspace config and plugins unless their files are hidden from the worker.
    deny_reads(
        &mut profile,
        "/[._]agents?/(mcp_config[.]json$|plugins(/|$))",
    );
    if !request.include_repo_instructions || request.sandbox_mode == SandboxMode::ReadOnly {
        deny_reads(&mut profile, "/hooks[.]json$");
    }
    if !request.include_repo_instructions {
        deny_reads(&mut profile, "/[._]agents?(/|$)");
        deny_reads(&mut profile, "/(agents|gemini)[.]md$");
    }
    let program = std::mem::replace(&mut spec.program, PathBuf::from("/usr/bin/sandbox-exec"));
    let executable = program
        .into_os_string()
        .into_string()
        .map_err(|_| ModuleError::other("The Antigravity CLI needs a UTF-8 install path"))?;
    spec.args
        .splice(..0, ["-p".to_owned(), profile, executable]);
    spec.args.push("--process-per-session".to_owned());
    if request.sandbox_mode == SandboxMode::FullAccess {
        spec.args.push("--dangerously-skip-permissions".to_owned());
    }
    Ok(spec)
}
