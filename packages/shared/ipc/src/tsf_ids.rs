//! Shared TSF COM/TIP identifiers owned across registration and runtime.

/// Stable CLSID used by the installer, registry, COM class factory, and TSF service.
pub const CLSID_YIVACY_IME_U128: u128 = 0x81071ad1_bcf4_4ee4_a598_93cc8954dc01;
/// Stable TSF language-profile GUID.
pub const GUID_YIVACY_PINYIN_PROFILE_U128: u128 = 0xd2a68c89_6cc1_4cff_b287_3824632b346a;
/// Simplified Chinese language id.
pub const LANG_CHINESE_SIMPLIFIED: u16 = 0x0804;
