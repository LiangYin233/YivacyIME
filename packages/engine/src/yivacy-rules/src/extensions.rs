use serde::{Deserialize, Serialize};

/// Candidate output conversion selected by the user.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenCcProfile {
    #[default]
    Unchanged,
    S2t,
    S2tw,
    S2twp,
    S2hk,
    S2hkp,
    T2s,
    T2tw,
    T2twp,
    T2hk,
    T2hkp,
    Tw2s,
    Tw2sp,
    Tw2t,
    Tw2tp,
    Hk2s,
    Hk2sp,
    Hk2t,
    Hk2tp,
}

impl OpenCcProfile {
    /// Every supported output profile in canonical order.
    pub const ALL: [Self; 19] = [
        Self::Unchanged,
        Self::S2t,
        Self::S2tw,
        Self::S2twp,
        Self::S2hk,
        Self::S2hkp,
        Self::T2s,
        Self::T2tw,
        Self::T2twp,
        Self::T2hk,
        Self::T2hkp,
        Self::Tw2s,
        Self::Tw2sp,
        Self::Tw2t,
        Self::Tw2tp,
        Self::Hk2s,
        Self::Hk2sp,
        Self::Hk2t,
        Self::Hk2tp,
    ];
}

/// Persisted settings that control candidate extensions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionConfig {
    pub emoji_enabled: bool,
    pub symbol_enabled: bool,
    pub opencc_profile: OpenCcProfile,
}

impl Default for ExtensionConfig {
    fn default() -> Self {
        Self {
            emoji_enabled: true,
            symbol_enabled: true,
            opencc_profile: OpenCcProfile::Unchanged,
        }
    }
}

/// How a host ends a cached composition when the engine cannot provide an
/// authoritative session update.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TeardownPolicy {
    /// Preserve a normal input pre-edit by committing it as literal text.
    CommitPreedit,
    /// Discard an extension pre-edit when its route is cancelled or lost.
    CancelComposition,
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(extensions);
}
