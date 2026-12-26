//! Timestamp formatting and local date-time sampling shared by the host and engine server.

use std::time::{SystemTime, UNIX_EPOCH};

pub use yivacy_rules::LocalDateTime;

/// Returns the current local date-time sampled from a single clock instant.
///
/// Uses the Windows local time zone on Windows and UTC (`utc_offset_minutes = 0`) on other targets.
pub fn local_date_time() -> LocalDateTime {
    sample().0
}

/// Returns the local wall-clock time as `YYYY-MM-DD HH:MM:SS.mmm`.
///
/// Uses the Windows local time zone on Windows and UTC on other targets.
pub fn timestamp() -> String {
    let (time, millis) = sample();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{millis:03}",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    )
}

pub fn timestamped(message: &str) -> String {
    format!("[{}] {message}", timestamp())
}

/// Formats Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_iso8601(unix_seconds: i64) -> String {
    let time = date_time_at(unix_seconds, 0);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    )
}

fn sample() -> (LocalDateTime, u32) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix_seconds = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
    (
        date_time_at(unix_seconds, utc_offset_minutes()),
        now.subsec_millis(),
    )
}

/// Breaks `unix_seconds` into calendar fields at a fixed UTC offset.
fn date_time_at(unix_seconds: i64, utc_offset_minutes: i16) -> LocalDateTime {
    let local = unix_seconds.saturating_add(i64::from(utc_offset_minutes) * 60);
    let days = local.div_euclid(86_400);
    let seconds = local.rem_euclid(86_400);
    // Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    LocalDateTime {
        year: year.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        month: month as u8,
        day: day as u8,
        // 1970-01-01 was a Thursday.
        weekday: (days + 4).rem_euclid(7) as u8,
        hour: (seconds / 3_600) as u8,
        minute: (seconds % 3_600 / 60) as u8,
        second: (seconds % 60) as u8,
        utc_offset_minutes,
        unix_seconds,
    }
}

#[cfg(windows)]
fn utc_offset_minutes() -> i16 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    const TIME_ZONE_ID_STANDARD: u32 = 1;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
    let mut zone = TIME_ZONE_INFORMATION::default();
    // SAFETY: `zone` is a valid out-pointer for the duration of the call.
    let id = unsafe { GetTimeZoneInformation(&mut zone) };
    if id == TIME_ZONE_ID_INVALID {
        return 0;
    }
    let bias = match id {
        TIME_ZONE_ID_STANDARD => zone.Bias.saturating_add(zone.StandardBias),
        TIME_ZONE_ID_DAYLIGHT => zone.Bias.saturating_add(zone.DaylightBias),
        _ => zone.Bias,
    };
    bias.checked_neg()
        .and_then(|minutes| i16::try_from(minutes).ok())
        .unwrap_or(0)
}

#[cfg(not(windows))]
fn utc_offset_minutes() -> i16 {
    0
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(log_timestamp);
}
