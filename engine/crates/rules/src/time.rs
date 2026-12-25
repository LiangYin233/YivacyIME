//! Local calendar date and time snapshot shared with extension and host code.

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
