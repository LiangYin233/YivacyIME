//! Reusable in-memory `OpenCC` candidate text projection.

use opencc_fmmseg::{OpenCC, OpenccConfig};
use std::sync::OnceLock;
use yivacy_rules::OpenCcProfile;

/// Reusable in-memory `OpenCC` converter for complete candidate strings.
pub(crate) struct CandidateTextConverter {
    converter: OnceLock<OpenCC>,
}

impl CandidateTextConverter {
    /// Creates an in-memory `OpenCC` converter configured for lazy single-threaded projection.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            converter: OnceLock::new(),
        }
    }

    /// Converts `text` according to `profile`.
    #[must_use]
    pub(crate) fn convert(&self, text: &str, profile: OpenCcProfile) -> String {
        let profile = match profile {
            OpenCcProfile::Unchanged => return text.to_owned(),
            OpenCcProfile::S2t => OpenccConfig::S2t,
            OpenCcProfile::S2tw => OpenccConfig::S2tw,
            OpenCcProfile::S2twp => OpenccConfig::S2twp,
            OpenCcProfile::S2hk => OpenccConfig::S2hk,
            OpenCcProfile::S2hkp => OpenccConfig::S2hkp,
        };
        let converter = self.converter.get_or_init(|| {
            let mut converter = OpenCC::new();
            converter.set_parallel(false);
            converter
        });
        converter.convert_with_config(text, profile, false)
    }
}

impl Default for CandidateTextConverter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(opencc);
}
