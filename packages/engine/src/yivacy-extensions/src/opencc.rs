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
