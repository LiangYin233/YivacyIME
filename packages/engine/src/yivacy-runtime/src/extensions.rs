//! Immutable resources and providers shared by candidate extensions.

use opencc_fmmseg::{OpenCC, OpenccConfig};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_pinyin::flatten_code;
use yivacy_rules::OpenCcProfile;
pub use yivacy_rules::TeardownPolicy;
use yivacy_types::{ErrorCode, YivacyError, MAX_COMMIT_UTF16};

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
        Self::from_json(
            include_str!("../../../../../assets/extensions/emoji.json"),
            None,
        )
        .expect("the built-in Emoji resource is valid")
    }

    pub fn lookup(&self, code: &str) -> &[EmojiValue] {
        let code = flatten_code(code);
        self.codes.get(&code).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn codes(&self) -> impl Iterator<Item = (&str, &[EmojiValue])> {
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
            if entry.codes.is_empty()
                || entry.emoji.is_empty()
                || entry.emoji.encode_utf16().count() > MAX_COMMIT_UTF16
            {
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

    pub(super) fn convert(&self, text: &mut String, profile: OpenCcProfile) {
        let profile = match profile {
            OpenCcProfile::Unchanged => return,
            OpenCcProfile::S2t => OpenccConfig::S2t,
            OpenCcProfile::T2s => OpenccConfig::T2s,
        };
        *text = self
            .converter
            .convert_with_config(text.as_str(), profile, false);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModeCandidate {
    pub text: String,
    pub annotation: Option<String>,
}

pub trait ModeProvider: Send + Sync {
    fn query(&self, query: &str, cancelled: &AtomicBool)
        -> Result<Vec<ModeCandidate>, YivacyError>;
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
        cancelled: &AtomicBool,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CandidateMetadata {
    pub canonical_text: String,
    pub token_path: Vec<yivacy_types::LearningToken>,
    pub learning_policy: LearningPolicy,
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
