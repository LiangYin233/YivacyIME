//! Timestamp formatting shared by the engine server and TSF diagnostics.

#[cfg(windows)]
#[allow(non_snake_case)]
#[repr(C)]
struct SystemTime {
    wYear: u16,
    wMonth: u16,
    wDayOfWeek: u16,
    wDay: u16,
    wHour: u16,
    wMinute: u16,
    wSecond: u16,
    wMilliseconds: u16,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(system_time: *mut SystemTime);
}

/// Returns a local wall-clock timestamp on Windows and UTC on other hosts.
pub fn timestamp() -> String {
    #[cfg(windows)]
    {
        let mut local = SystemTime {
            wYear: 0,
            wMonth: 0,
            wDayOfWeek: 0,
            wDay: 0,
            wHour: 0,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        // GetLocalTime fills the provided SYSTEMTIME structure synchronously.
        unsafe { GetLocalTime(&mut local) };
        format_fields(
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
            local.wSecond,
            local.wMilliseconds,
        )
    }

    #[cfg(not(windows))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};

        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        format_utc_millis(elapsed.as_millis())
    }
}

pub fn timestamped(message: &str) -> String {
    format!("[{}] {message}", timestamp())
}

fn format_fields(
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millisecond: u16,
) -> String {
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millisecond:03}")
}

#[cfg(not(windows))]
fn format_utc_millis(milliseconds: u128) -> String {
    let seconds = milliseconds / 1_000;
    let day_count = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let seconds_of_day = (seconds % 86_400) as u32;
    let millisecond = (milliseconds % 1_000) as u16;

    let (year, month, day) = civil_from_days(day_count);

    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format_fields(
        year as u16,
        month as u16,
        day as u16,
        hour as u16,
        minute as u16,
        second as u16,
        millisecond,
    )
}

/// Converts days since 1970-01-01 to a Gregorian date.
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted_days = days.saturating_add(719_468);
    let era = shifted_days.div_euclid(146_097);
    let day_of_era = shifted_days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);

    (year, month, day)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(log_timestamp);
}
