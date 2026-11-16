//! Immutable resources and providers shared by candidate extensions.

use opencc_fmmseg::{OpenCC, OpenccConfig};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_pinyin::flatten_code;
pub use yivacy_rules::{OpenCcProfile, TeardownPolicy};
use yivacy_types::{is_cancelled, is_valid_entry_text, ErrorCode, YivacyError};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmojiValue {
    pub emoji: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct EmojiSourceEntry {
    codes: Vec<String>,
    emoji: String,
    #[serde(default)]
    label: Option<String>,
}

/// A pinyin-code-to-Emoji table. Each code keeps the source order of its values.
#[derive(Clone, Debug, Default)]
pub struct EmojiTable {
    codes: BTreeMap<String, Vec<EmojiValue>>,
}

impl EmojiTable {
    pub fn from_json(builtin_json: &str, user_json: Option<&str>) -> Result<Self, YivacyError> {
        let mut table = Self::default();
        table.apply_source(builtin_json)?;
        if let Some(user_json) = user_json {
            table.apply_source(user_json)?;
        }
        Ok(table)
    }

    pub fn builtin() -> Self {
        Self::from_json(include_str!("../../assets/extensions/emoji.json"), None)
            .expect("the built-in Emoji resource is valid")
    }

    pub fn lookup(&self, code: &str) -> &[EmojiValue] {
        let code = flatten_code(code);
        self.codes.get(&code).map(Vec::as_slice).unwrap_or(&[])
    }

    #[cfg(test)]
    pub(crate) fn codes(&self) -> impl Iterator<Item = (&str, &[EmojiValue])> {
        self.codes
            .iter()
            .map(|(code, values)| (code.as_str(), values.as_slice()))
    }

    fn apply_source(&mut self, json: &str) -> Result<(), YivacyError> {
        let entries: Vec<EmojiSourceEntry> =
            serde_json::from_str(json).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let mut source_codes = BTreeMap::<String, Vec<EmojiValue>>::new();
        let mut source_pairs = BTreeSet::new();
        for entry in entries {
            if entry.codes.is_empty() || !is_valid_entry_text(&entry.emoji) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            for raw_code in entry.codes {
                let code = flatten_code(&raw_code);
                if code.is_empty()
                    || !code
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                    || !source_pairs.insert((code.clone(), entry.emoji.clone()))
                {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                source_codes.entry(code).or_default().push(EmojiValue {
                    emoji: entry.emoji.clone(),
                    label: entry.label.clone(),
                });
            }
        }
        self.codes.extend(source_codes);
        Ok(())
    }
}

/// Reusable in-memory OpenCC converter for complete candidate strings.
pub(super) struct CandidateTextConverter {
    converter: OpenCC,
}

impl CandidateTextConverter {
    pub(super) fn new() -> Self {
        let mut converter = OpenCC::new();
        converter.set_parallel(false);
        Self { converter }
    }

    pub(super) fn convert(&self, text: &str, profile: OpenCcProfile) -> String {
        let profile = match profile {
            OpenCcProfile::Unchanged => return text.to_owned(),
            OpenCcProfile::S2t => OpenccConfig::S2t,
            OpenCcProfile::S2tw => OpenccConfig::S2tw,
            OpenCcProfile::S2twp => OpenccConfig::S2twp,
            OpenCcProfile::S2hk => OpenccConfig::S2hk,
            OpenCcProfile::S2hkp => OpenccConfig::S2hkp,
            OpenCcProfile::T2s => OpenccConfig::T2s,
            OpenCcProfile::T2tw => OpenccConfig::T2tw,
            OpenCcProfile::T2twp => OpenccConfig::T2twp,
            OpenCcProfile::T2hk => OpenccConfig::T2hk,
            OpenCcProfile::T2hkp => OpenccConfig::T2hkp,
            OpenCcProfile::Tw2s => OpenccConfig::Tw2s,
            OpenCcProfile::Tw2sp => OpenccConfig::Tw2sp,
            OpenCcProfile::Tw2t => OpenccConfig::Tw2t,
            OpenCcProfile::Tw2tp => OpenccConfig::Tw2tp,
            OpenCcProfile::Hk2s => OpenccConfig::Hk2s,
            OpenCcProfile::Hk2sp => OpenccConfig::Hk2sp,
            OpenCcProfile::Hk2t => OpenccConfig::Hk2t,
            OpenCcProfile::Hk2tp => OpenccConfig::Hk2tp,
        };
        self.converter.convert_with_config(text, profile, false)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeCandidate {
    pub text: String,
    pub annotation: Option<String>,
}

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
        if is_cancelled(cancelled) {
            return Ok(Vec::new());
        }
        let now = (self.clock)();
        if is_cancelled(cancelled) {
            return Ok(Vec::new());
        }

        const WEEKDAYS: [&str; 7] = [
            "星期日",
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
        ];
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

pub trait ModeProvider: Send + Sync {
    fn query(
        &self,
        query: &str,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<ModeCandidate>, YivacyError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ModeMatch<'a> {
    pub(super) command: &'a str,
    pub(super) query: &'a str,
}

#[derive(Default)]
pub struct ModeRegistry {
    providers: BTreeMap<String, Arc<dyn ModeProvider>>,
}

impl ModeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        command: impl Into<String>,
        provider: Arc<dyn ModeProvider>,
    ) -> Result<(), YivacyError> {
        let command = command.into();
        if command.is_empty() || command.contains('\\') || self.providers.contains_key(&command) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.providers.insert(command, provider);
        Ok(())
    }

    pub(super) fn resolve<'a>(&self, raw_input: &'a str) -> Option<ModeMatch<'a>> {
        let (command, query) = raw_input.split_once('\\')?;
        self.providers
            .contains_key(command)
            .then_some(ModeMatch { command, query })
    }

    pub(super) fn contains_command(&self, command: &str) -> bool {
        self.providers.contains_key(command)
    }

    pub(super) fn query(
        &self,
        mode: &ModeMatch<'_>,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<ModeCandidate>, YivacyError> {
        self.providers
            .get(mode.command)
            .expect("mode match came from this registry")
            .query(mode.query, cancelled)
    }
}

pub struct ExtensionResources {
    pub emoji_table: EmojiTable,
    pub(super) text_converter: CandidateTextConverter,
    pub mode_registry: ModeRegistry,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LearningPolicy {
    Learn,
    Skip,
}

impl ExtensionResources {
    pub fn new(emoji_table: EmojiTable, mode_registry: ModeRegistry) -> Self {
        Self {
            emoji_table,
            text_converter: CandidateTextConverter::new(),
            mode_registry,
        }
    }
}

impl Default for ExtensionResources {
    fn default() -> Self {
        Self::new(EmojiTable::builtin(), ModeRegistry::new())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(extensions);
}
