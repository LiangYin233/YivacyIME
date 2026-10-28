use serde::{Deserialize, Serialize};

/// Candidate output conversion selected by the user.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenCcProfile {
    #[default]
    Unchanged,
    S2t,
    T2s,
}

/// Persisted settings that control candidate extensions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionConfig {
    pub emoji_enabled: bool,
    pub opencc_profile: OpenCcProfile,
}

impl Default for ExtensionConfig {
    fn default() -> Self {
        Self {
            emoji_enabled: true,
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
    rules_tests!(extensions);
}
