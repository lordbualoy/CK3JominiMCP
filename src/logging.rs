//! Minimal stderr-only logging.
//!
//! Stdout is reserved exclusively for MCP protocol frames. Every log line is
//! written to stderr with a UTC timestamp and a level prefix.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

static QUIET: AtomicBool = AtomicBool::new(false);

/// Silence informational logs (errors and warnings are still printed).
pub fn set_quiet(quiet: bool) {
    QUIET.store(quiet, Ordering::Relaxed);
}

fn emit(level: &str, message: std::fmt::Arguments<'_>) {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "[{now}] [{level}] {message}");
}

pub fn info(message: std::fmt::Arguments<'_>) {
    if !QUIET.load(Ordering::Relaxed) {
        emit("INFO", message);
    }
}

pub fn warn(message: std::fmt::Arguments<'_>) {
    emit("WARN", message);
}

pub fn error(message: std::fmt::Arguments<'_>) {
    emit("ERROR", message);
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { $crate::logging::info(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { $crate::logging::warn(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::logging::error(format_args!($($arg)*)) };
}
