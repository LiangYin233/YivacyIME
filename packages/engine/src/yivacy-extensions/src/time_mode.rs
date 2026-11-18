//! Built-in `time\` extension provider backed by an injected local clock.

use crate::mode::{ModeCandidate, ModeProvider};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_types::{is_cancelled, YivacyError};

/// Platform-neutral local wall-clock snapshot consumed by [`TimeModeProvider`].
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

/// Built-in `time\` extension provider backed by an injected local clock.
pub struct TimeModeProvider {
    clock: Arc<dyn Fn() -> LocalDateTime + Send + Sync>,
}

impl TimeModeProvider {
    /// Creates a provider that queries `clock` for the current local date and time.
    pub fn new<F>(clock: F) -> Self
    where
        F: Fn() -> LocalDateTime + Send + Sync + 'static,
    {
        Self {
            clock: Arc::new(clock),
        }
    }
}

impl ModeProvider for TimeModeProvider {
    fn query(
        &self,
        query: &str,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<ModeCandidate>, YivacyError> {
        const WEEKDAYS: [&str; 7] = [
            "星期日",
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
        ];

        if is_cancelled(cancelled) {
            return Ok(Vec::new());
        }
        let now = (self.clock)();
        if is_cancelled(cancelled) {
            return Ok(Vec::new());
        }

        let needle = query.trim().to_ascii_lowercase();
        let weekday = WEEKDAYS.get(usize::from(now.weekday)).copied();
        let offset_sign = if now.utc_offset_minutes >= 0 {
            '+'
        } else {
            '-'
        };
        let offset_abs = now.utc_offset_minutes.unsigned_abs();
        let offset_hours = offset_abs / 60;
        let offset_minutes = offset_abs % 60;

        let mut candidates = Vec::with_capacity(12);
        let mut push = |keywords: &[&str], annotation: &'static str, build: &dyn Fn() -> String| {
            if needle.is_empty() || keywords.iter().any(|keyword| keyword.starts_with(&needle)) {
                candidates.push(ModeCandidate {
                    text: build(),
                    annotation: Some(annotation.to_owned()),
                });
            }
        };

        push(&["dt", "now"], "日期时间", &|| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                now.year, now.month, now.day, now.hour, now.minute, now.second
            )
        });
        push(&["d", "date"], "日期", &|| {
            format!("{:04}-{:02}-{:02}", now.year, now.month, now.day)
        });
        push(&["t", "time"], "时间", &|| {
            format!("{:02}:{:02}:{:02}", now.hour, now.minute, now.second)
        });
        push(&["t", "time", "hm"], "时分", &|| {
            format!("{:02}:{:02}", now.hour, now.minute)
        });
        push(&["zh", "cn", "d", "date"], "中文日期", &|| {
            format!("{}年{}月{}日", now.year, now.month, now.day)
        });
        if let Some(weekday) = weekday {
            push(&["w", "week", "zh", "cn"], "星期", &|| {
                format!("{}年{}月{}日 {weekday}", now.year, now.month, now.day)
            });
        }
        push(&["zh", "cn", "dt"], "中文时间", &|| {
            format!(
                "{}年{}月{}日 {:02}时{:02}分{:02}秒",
                now.year, now.month, now.day, now.hour, now.minute, now.second
            )
        });
        if let Some(weekday) = weekday {
            push(&["w", "week"], "星期", &|| weekday.to_owned());
        }
        push(&["d", "date", "slash"], "斜杠", &|| {
            format!("{:04}/{:02}/{:02}", now.year, now.month, now.day)
        });
        push(&["c", "compact", "num"], "紧凑", &|| {
            format!("{:04}{:02}{:02}", now.year, now.month, now.day)
        });
        push(&["iso", "utc"], "ISO 8601", &|| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{offset_sign}{offset_hours:02}:{offset_minutes:02}",
                now.year, now.month, now.day, now.hour, now.minute, now.second
            )
        });
        push(&["ts", "unix", "stamp"], "时间戳", &|| {
            now.unix_seconds.to_string()
        });

        Ok(candidates)
    }
}
