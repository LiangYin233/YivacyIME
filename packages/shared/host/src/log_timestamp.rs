//! Timestamp formatting and local date-time sampling shared by the host and engine server.

/// Local calendar date, wall-clock time, UTC offset, and Unix seconds sampled from one instant.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    /// Day of week where `0` is Sunday and `6` is Saturday.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub utc_offset_minutes: i16,
    pub unix_seconds: i64,
}

#[cfg(any(windows, test))]
#[allow(non_snake_case)]
#[derive(Clone, Copy, Default)]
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
#[allow(non_snake_case)]
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct FileTime {
    dwLowDateTime: u32,
    dwHighDateTime: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(system_time: *mut SystemTime);
    fn GetSystemTimeAsFileTime(system_time_as_file_time: *mut FileTime);
    fn FileTimeToSystemTime(file_time: *const FileTime, system_time: *mut SystemTime) -> i32;
    fn SystemTimeToTzSpecificLocalTime(
        time_zone_information: *const std::ffi::c_void,
        universal_time: *const SystemTime,
        local_time: *mut SystemTime,
    ) -> i32;
}

/// Seconds between the Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
#[cfg(windows)]
const FILETIME_UNIX_EPOCH_TICKS: i128 = 116_444_736_000_000_000;

/// Returns the current local date-time sampled from a single clock instant.
pub fn local_date_time() -> LocalDateTime {
    #[cfg(windows)]
    {
        let mut file_time = FileTime::default();
        let mut utc = SystemTime::default();
        let mut local = SystemTime::default();
        unsafe {
            GetSystemTimeAsFileTime(&mut file_time);
            let converted = FileTimeToSystemTime(&file_time, &mut utc) != 0
                && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0;
            if !converted {
                GetLocalTime(&mut local);
                utc = local;
            }
        }
        let ticks =
            (u64::from(file_time.dwHighDateTime) << 32) | u64::from(file_time.dwLowDateTime);
        let unix_seconds =
            i64::try_from((i128::from(ticks) - FILETIME_UNIX_EPOCH_TICKS).div_euclid(10_000_000))
                .unwrap_or(0);
        date_time_from_utc_and_local(unix_seconds, &utc, &local)
    }

    #[cfg(not(windows))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};

        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let unix_seconds = i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX);
        utc_date_time_from_unix_seconds(unix_seconds)
    }
}

#[cfg(any(windows, test))]
fn date_time_from_utc_and_local(
    unix_seconds: i64,
    utc: &SystemTime,
    local: &SystemTime,
) -> LocalDateTime {
    let utc_epoch = epoch_seconds_from_system_time(utc);
    let local_epoch = epoch_seconds_from_system_time(local);
    let utc_offset_minutes = i16::try_from((local_epoch - utc_epoch) / 60).unwrap_or(0);
    LocalDateTime {
        year: i32::from(local.wYear),
        month: local.wMonth as u8,
        day: local.wDay as u8,
        weekday: (local.wDayOfWeek % 7) as u8,
        hour: local.wHour as u8,
        minute: local.wMinute as u8,
        second: local.wSecond as u8,
        utc_offset_minutes,
        unix_seconds,
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn utc_date_time_from_unix_seconds(unix_seconds: i64) -> LocalDateTime {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    // 1970-01-01 was a Thursday (`4` when Sunday is `0`).
    let weekday = (days + 4).rem_euclid(7) as u8;
    LocalDateTime {
        year: i32::try_from(year).unwrap_or(1970),
        month: month as u8,
        day: day as u8,
        weekday,
        hour: (seconds_of_day / 3_600) as u8,
        minute: ((seconds_of_day % 3_600) / 60) as u8,
        second: (seconds_of_day % 60) as u8,
        utc_offset_minutes: 0,
        unix_seconds,
    }
}

#[cfg(any(windows, test))]
fn epoch_seconds_from_system_time(time: &SystemTime) -> i64 {
    days_from_civil(
        i64::from(time.wYear),
        i64::from(time.wMonth),
        i64::from(time.wDay),
    ) * 86_400
        + i64::from(time.wHour) * 3_600
        + i64::from(time.wMinute) * 60
        + i64::from(time.wSecond)
}

/// Converts a Gregorian date to days since 1970-01-01.
#[cfg(any(windows, test))]
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Returns a local wall-clock timestamp on Windows and UTC on other hosts.
pub fn timestamp() -> String {
    #[cfg(windows)]
    {
        let mut local = SystemTime::default();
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
    yivacy_tests!(log_timestamp);
}
