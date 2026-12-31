//! Offline candidate text projection using Ferrous OpenCC's built-in profiles.

use ferrous_opencc::{OpenCC, config::BuiltinConfig};
use std::sync::LazyLock;
use yivacy_types::OpenCcProfile;

fn builtin(config: BuiltinConfig) -> OpenCC {
    OpenCC::from_config(config).expect("valid embedded OpenCC configuration")
}

/// Converts `text` with the selected built-in OpenCC profile.
#[must_use]
pub fn convert(text: &str, profile: OpenCcProfile) -> String {
    static S2T: LazyLock<OpenCC> = LazyLock::new(|| builtin(BuiltinConfig::S2t));
    static S2TW: LazyLock<OpenCC> = LazyLock::new(|| builtin(BuiltinConfig::S2tw));
    static S2TWP: LazyLock<OpenCC> = LazyLock::new(|| builtin(BuiltinConfig::S2twp));
    static S2HK: LazyLock<OpenCC> = LazyLock::new(|| builtin(BuiltinConfig::S2hk));

    let converter = match profile {
        OpenCcProfile::Unchanged => return text.to_owned(),
        OpenCcProfile::S2t => &S2T,
        OpenCcProfile::S2tw => &S2TW,
        OpenCcProfile::S2twp => &S2TWP,
        OpenCcProfile::S2hk => &S2HK,
    };
    converter.convert(text)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(opencc);
}
