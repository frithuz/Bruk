//! Small cross-cutting utility functions and application version constants.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Current Bruk desktop application version reported by this build.
pub const BRUK_APP_VERSION: &str = "0.9.0";

/// Current Bruk SQLite/domain schema version required by this build.
pub const BRUK_DATA_SCHEMA: u32 = 7;

/// Expands a leading `~` or `~/` using the current user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(trimmed)
}

/// Returns whether `path` points to an existing regular executable file.
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && metadata_is_executable(&metadata)
}

/// Returns whether file metadata grants execute permission.
#[cfg(unix)]
pub fn metadata_is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

/// Returns whether file metadata grants execute permission.
#[cfg(not(unix))]
pub fn metadata_is_executable(_metadata: &fs::Metadata) -> bool {
    true
}

/// The time now, from the system's clock. Outside the module crates, which can't depend on this
/// one, Bruk reads the wall clock here and nowhere else (clippy.toml), so what reads it is easy to
/// find, and a test that does reads it on purpose.
#[allow(
    clippy::disallowed_methods,
    reason = "the clock the rest of Bruk reads the system time from"
)]
pub fn system_time_now() -> SystemTime {
    SystemTime::now()
}

/// Current Unix timestamp in whole seconds.
pub fn current_unix_seconds() -> i64 {
    system_time_now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current Unix timestamp in milliseconds.
pub fn current_unix_millis() -> i64 {
    system_time_now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Millionths of a dollar to cents, rounded half up.
pub fn micros_to_cents(micros: u64) -> u64 {
    micros.saturating_add(5_000) / 10_000
}

/// Cents to millionths of a dollar.
pub fn cents_to_micros(cents: u64) -> u64 {
    cents.saturating_mul(10_000)
}

/// Formats cents as `$200.00`.
pub fn format_dollars_cents(cents: u64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// Formats a cost in cents as `$0.84`, or `~$0.84` when it is an agent's own figure at list
/// prices rather than what was billed (Claude's on a subscription, at API rates).
pub fn format_cost_cents(cents: u64, is_estimate: bool) -> String {
    let amount = format_dollars_cents(cents);
    if is_estimate {
        format!("~{amount}")
    } else {
        amount
    }
}

/// Formats a cost in millionths of a dollar as [`format_cost_cents`] does, rounded to the
/// nearest cent.
pub fn format_cost_micros(micros: u64, is_estimate: bool) -> String {
    format_cost_cents(micros_to_cents(micros), is_estimate)
}

/// Show measured run, step and subagent time in minutes and whole seconds.
pub fn format_duration_ms(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Formats a length of time in words: "10 minutes", "1 minute", "90 seconds", "250 ms".
pub fn format_span(span: Duration) -> String {
    let secs = span.as_secs();
    let plural = |n: u64, unit: &str| {
        if n == 1 {
            format!("1 {unit}")
        } else {
            format!("{n} {unit}s")
        }
    };
    if secs >= 60 && secs.is_multiple_of(60) {
        plural(secs / 60, "minute")
    } else if secs >= 1 {
        plural(secs, "second")
    } else {
        format!("{} ms", span.as_millis())
    }
}

/// Formats cents as `$200` when whole dollars, or `$25.50` otherwise.
pub fn format_whole_or_cents(cents: u64) -> String {
    if cents.is_multiple_of(100) {
        format!("${}", cents / 100)
    } else {
        format_dollars_cents(cents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costs_round_to_the_nearest_cent() {
        assert_eq!(micros_to_cents(0), 0);
        assert_eq!(micros_to_cents(4_999), 0);
        assert_eq!(micros_to_cents(5_000), 1);
        assert_eq!(micros_to_cents(12_345), 1);
        assert_eq!(micros_to_cents(1_234_567), 123);
        assert_eq!(cents_to_micros(123), 1_230_000);
        assert_eq!(cents_to_micros(u64::MAX), u64::MAX);
        assert_eq!(format_cost_micros(1_234_567, false), "$1.23");
        assert_eq!(format_cost_micros(4_000, true), "~$0.00");
    }
}
