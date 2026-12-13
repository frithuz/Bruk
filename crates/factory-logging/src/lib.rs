//! macOS Unified Logging (`os_log`) bridge and boot instrumentation (`os_signpost`).

pub mod boot_log;
mod interval;
pub mod system_log;

pub use interval::Interval;
