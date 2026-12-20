//! Timestamp formatting and local date-time sampling shared by the host and engine server.

use chrono::{Datelike, Local, Timelike};

pub use yivacy_rules::LocalDateTime;

/// Returns the current local date-time sampled from a single clock instant.
pub fn local_date_time() -> LocalDateTime {
    let now = Local::now();
    LocalDateTime {
        year: now.year(),
        month: now.month() as u8,
        day: now.day() as u8,
        weekday: now.weekday().num_days_from_sunday() as u8,
        hour: now.hour() as u8,
        minute: now.minute() as u8,
        second: now.second() as u8,
        utc_offset_minutes: i16::try_from(now.offset().local_minus_utc() / 60).unwrap_or(0),
        unix_seconds: now.timestamp(),
    }
}

/// Returns the local wall-clock time as `YYYY-MM-DD HH:MM:SS.mmm`.
pub fn timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

pub fn timestamped(message: &str) -> String {
    format!("[{}] {message}", timestamp())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(log_timestamp);
}
